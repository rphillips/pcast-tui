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

// ---- Show notes (public: GET podcast-api.pocketcasts.com/episode/show_notes/{uuid}) ----

#[derive(Deserialize)]
pub(crate) struct ShowNotesResponse {
    #[serde(default)]
    pub show_notes: Option<String>,
}

// ---- Images (public: GET podcast-api.pocketcasts.com/mobile/show_notes/full/{uuid}) ----

/// A podcast's episodes with their show notes, transcripts and images, of
/// which only the images are used here.
#[derive(Deserialize)]
pub(crate) struct EpisodeImagesResponse {
    podcast: EpisodeImages,
}

#[derive(Deserialize)]
struct EpisodeImages {
    #[serde(default)]
    episodes: Vec<EpisodeImage>,
}

#[derive(Deserialize)]
struct EpisodeImage {
    uuid: String,
    #[serde(default)]
    image: Option<String>,
}

impl EpisodeImagesResponse {
    /// Links by episode uuid.
    pub(crate) fn into_links(self) -> HashMap<String, String> {
        let episodes = self.podcast.episodes.into_iter();
        episodes
            .filter_map(|e| Some((e.uuid, e.image.filter(|url| !url.is_empty())?)))
            .collect()
    }
}

// ---- New releases (POST /user/new_releases, with an empty object) ----

#[derive(Deserialize)]
pub(crate) struct NewReleasesResponse {
    #[serde(default)]
    episodes: Vec<ReleasedEpisode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleasedEpisode {
    uuid: String,
    title: Option<String>,
    url: Option<String>,
    file_type: Option<String>,
    published: Option<String>,
    episode_type: Option<String>,
    /// Seconds.
    duration: Option<f64>,
    /// Seconds.
    played_up_to: Option<f64>,
    playing_status: Option<i32>,
    is_deleted: Option<bool>,
    starred: Option<bool>,
    #[serde(default)]
    podcast_uuid: String,
    podcast_title: Option<String>,
}

/// A recent episode of a subscribed podcast.
#[derive(Debug, Clone)]
pub struct NewRelease {
    pub podcast_uuid: String,
    pub podcast_title: String,
    pub episode: Episode,
}

impl NewReleasesResponse {
    /// The episodes, newest first.
    pub(crate) fn into_releases(self) -> Vec<NewRelease> {
        let mut releases: Vec<NewRelease> = self
            .episodes
            .into_iter()
            .map(|e| {
                let played_up_to = e.played_up_to.unwrap_or(0.0) as u64;
                NewRelease {
                    podcast_uuid: e.podcast_uuid,
                    podcast_title: e.podcast_title.unwrap_or_default(),
                    episode: Episode {
                        uuid: e.uuid,
                        title: e.title.unwrap_or_default(),
                        published: e.published,
                        duration: e.duration.map(|d| d as u64).filter(|&d| d > 0),
                        url: e.url,
                        file_type: e.file_type,
                        file_size: None,
                        episode_type: e.episode_type,
                        archived: e.is_deleted.unwrap_or(false),
                        starred: e.starred.unwrap_or(false),
                        status: PlayingStatus::from_sync(e.playing_status, played_up_to),
                        played_up_to,
                    },
                }
            })
            .collect();
        releases.sort_by(|a, b| b.episode.published.cmp(&a.episode.published));
        releases
    }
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

/// Body of POST /sync/update_episodes_archive.
#[derive(Serialize)]
pub(crate) struct ArchiveRequest<'a> {
    pub episodes: [EpisodeRef<'a>; 1],
    /// False to unarchive.
    pub archive: bool,
}

#[derive(Serialize)]
pub(crate) struct EpisodeRef<'a> {
    pub uuid: &'a str,
    pub podcast: &'a str,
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
    fn archive_request_matches_server_format() {
        let request = ArchiveRequest {
            episodes: [EpisodeRef {
                uuid: "ep",
                podcast: "pod",
            }],
            archive: true,
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({"episodes": [{"uuid": "ep", "podcast": "pod"}], "archive": true})
        );
    }

    #[test]
    fn parses_new_releases() {
        let response: NewReleasesResponse = serde_json::from_value(serde_json::json!({
            "total": 2,
            "episodes": [
                {"uuid": "old", "title": null, "podcastUuid": "p", "published": "2026-12-01T00:00:00Z"},
                {
                    "uuid": "new", "url": "https://x/new.mp3", "published": "2026-12-11T04:30:00Z",
                    "duration": 11011, "fileType": "audio/mp3", "title": "New", "size": "0",
                    "playingStatus": 2, "playedUpTo": 60, "starred": true, "podcastUuid": "p",
                    "podcastTitle": "Pod", "episodeType": "full", "episodeSeason": 0,
                    "episodeNumber": 0, "isDeleted": false, "author": "A", "bookmarks": []
                }
            ]
        }))
        .unwrap();
        let releases = response.into_releases();
        let uuids: Vec<&str> = releases.iter().map(|r| r.episode.uuid.as_str()).collect();
        assert_eq!(uuids, ["new", "old"]);
        assert_eq!(releases[0].podcast_title, "Pod");
        assert_eq!(releases[0].episode.remaining(), Some(10951));
        assert!(releases[0].episode.starred && !releases[0].episode.archived);
        assert_eq!(releases[1].episode.status, PlayingStatus::NotPlayed);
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
