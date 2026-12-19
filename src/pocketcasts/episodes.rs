//! Episode lists: public catalog metadata merged with the user's sync state.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

// ---- Public catalog (podcast-api.pocketcasts.com/podcast/full/{uuid}) ----

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CatalogResponse {
    pub podcast: CatalogPodcast,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CatalogPodcast {
    #[serde(default)]
    pub episodes: Vec<CatalogEpisode>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CatalogEpisode {
    pub uuid: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub file_type: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
    /// Seconds.
    #[serde(default)]
    pub duration: Option<u64>,
    /// RFC 3339 timestamp, e.g. "2026-12-16T12:00:00Z".
    #[serde(default)]
    pub published: Option<String>,
    /// "full", "trailer" or "bonus".
    #[serde(default, rename = "type")]
    pub episode_type: Option<String>,
}

// ---- User sync state (POST /user/podcast/episodes) ----

#[derive(Serialize)]
pub(crate) struct EpisodeSyncRequest<'a> {
    pub uuid: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct EpisodeSyncResponse {
    #[serde(default)]
    pub episodes: Vec<EpisodeSync>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EpisodeSync {
    pub uuid: String,
    #[serde(default)]
    pub duration: Option<u64>,
    #[serde(default)]
    pub playing_status: Option<i32>,
    /// Seconds.
    #[serde(default)]
    pub played_up_to: Option<u64>,
    /// The API calls archived episodes "deleted".
    #[serde(default, rename = "isDeleted")]
    pub archived: Option<bool>,
    #[serde(default)]
    pub starred: Option<bool>,
}

/// Body of POST /sync/update_episode.
#[derive(Serialize)]
pub(crate) struct EpisodeProgressRequest<'a> {
    pub uuid: &'a str,
    pub podcast: &'a str,
    /// Seconds.
    pub position: u64,
    /// Seconds.
    pub duration: u64,
    pub status: i32,
}

// ---- Merged view ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayingStatus {
    #[default]
    NotPlayed,
    InProgress,
    Played,
}

impl PlayingStatus {
    /// The server's encoding: 1 = not played, 2 = in progress, 3 = played.
    pub(crate) fn to_server(self) -> i32 {
        match self {
            Self::NotPlayed => 1,
            Self::InProgress => 2,
            Self::Played => 3,
        }
    }

    fn from_sync(status: Option<i32>, played_up_to: u64) -> Self {
        match status {
            Some(3) => Self::Played,
            Some(2) => Self::InProgress,
            _ if played_up_to > 0 => Self::InProgress,
            _ => Self::NotPlayed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Episode {
    pub uuid: String,
    pub title: String,
    pub published: Option<String>,
    /// Seconds.
    pub duration: Option<u64>,
    pub url: Option<String>,
    pub file_type: Option<String>,
    pub file_size: Option<u64>,
    pub episode_type: Option<String>,
    pub archived: bool,
    pub starred: bool,
    pub status: PlayingStatus,
    /// Seconds.
    pub played_up_to: u64,
}

impl Episode {
    /// Seconds left to play, for an episode that's been started.
    pub fn remaining(&self) -> Option<u64> {
        match self.status {
            PlayingStatus::InProgress => self.duration.map(|d| d.saturating_sub(self.played_up_to)),
            _ => None,
        }
    }
}

/// Combine catalog metadata with the user's sync state, newest first.
/// Episodes the user has no state for are treated as new and unarchived.
pub(crate) fn merge(catalog: Vec<CatalogEpisode>, sync: Vec<EpisodeSync>) -> Vec<Episode> {
    let mut sync: HashMap<String, EpisodeSync> =
        sync.into_iter().map(|s| (s.uuid.clone(), s)).collect();

    let mut episodes: Vec<Episode> = catalog
        .into_iter()
        .map(|c| {
            let s = sync.remove(&c.uuid);
            let played_up_to = s.as_ref().and_then(|s| s.played_up_to).unwrap_or(0);
            Episode {
                status: PlayingStatus::from_sync(
                    s.as_ref().and_then(|s| s.playing_status),
                    played_up_to,
                ),
                archived: s.as_ref().and_then(|s| s.archived).unwrap_or(false),
                starred: s.as_ref().and_then(|s| s.starred).unwrap_or(false),
                duration: c.duration.or(s.as_ref().and_then(|s| s.duration)),
                played_up_to,
                uuid: c.uuid,
                title: c.title,
                published: c.published,
                url: c.url,
                file_type: c.file_type,
                file_size: c.file_size,
                episode_type: c.episode_type,
            }
        })
        .collect();

    // RFC 3339 UTC timestamps sort correctly as strings.
    episodes.sort_by(|a, b| b.published.cmp(&a.published));
    episodes
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merges_catalog_with_sync_state() {
        let catalog: CatalogResponse = serde_json::from_value(json!({
            "episode_count": 3,
            "podcast": {
                "uuid": "p",
                "title": "Pod",
                "episodes": [
                    {"uuid": "old", "title": "Old", "published": "2026-01-01T00:00:00Z", "duration": 600},
                    {"uuid": "new", "title": "New", "published": "2026-12-01T00:00:00Z", "duration": 3600, "type": "full"},
                    {"uuid": "mid", "title": "Mid", "published": "2026-06-01T00:00:00Z"}
                ]
            }
        }))
        .unwrap();
        let sync: EpisodeSyncResponse = serde_json::from_value(json!({
            "episodesSortOrder": 3,
            "episodes": [
                {"uuid": "old", "isDeleted": true, "playingStatus": 3, "playedUpTo": 600},
                {"uuid": "new", "playingStatus": 2, "playedUpTo": 1200, "starred": true},
                {"uuid": "mid", "duration": 900},
                {"uuid": "gone", "isDeleted": false}
            ]
        }))
        .unwrap();

        let eps = merge(catalog.podcast.episodes, sync.episodes);
        let uuids: Vec<&str> = eps.iter().map(|e| e.uuid.as_str()).collect();
        assert_eq!(uuids, ["new", "mid", "old"]);

        assert_eq!(eps[0].status, PlayingStatus::InProgress);
        assert!(eps[0].starred && !eps[0].archived);
        assert_eq!(eps[0].remaining(), Some(2400));

        assert_eq!(eps[1].status, PlayingStatus::NotPlayed);
        assert_eq!(eps[1].duration, Some(900), "falls back to sync duration");

        assert!(eps[2].archived);
        assert_eq!(eps[2].status, PlayingStatus::Played);
        assert_eq!(eps[2].remaining(), None);
    }

    #[test]
    fn progress_request_matches_server_format() {
        let body = EpisodeProgressRequest {
            uuid: "ep",
            podcast: "pod",
            position: 1234,
            duration: 3600,
            status: PlayingStatus::InProgress.to_server(),
        };
        assert_eq!(
            serde_json::to_value(&body).unwrap(),
            json!({"uuid": "ep", "podcast": "pod", "position": 1234, "duration": 3600, "status": 2})
        );
        assert_eq!(PlayingStatus::NotPlayed.to_server(), 1);
        assert_eq!(PlayingStatus::Played.to_server(), 3);
    }

    #[test]
    fn episodes_without_sync_state_are_unarchived() {
        let catalog = vec![CatalogEpisode {
            uuid: "a".into(),
            title: "A".into(),
            url: None,
            file_type: None,
            file_size: None,
            duration: None,
            published: None,
            episode_type: None,
        }];
        let eps = merge(catalog, vec![]);
        assert!(!eps[0].archived);
        assert_eq!(eps[0].status, PlayingStatus::NotPlayed);
    }
}
