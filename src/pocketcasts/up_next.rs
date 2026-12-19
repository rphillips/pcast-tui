//! The Up Next queue, via the web player's endpoints.
//!
//! The queue's first episode is the current one. Reading uses
//! `POST /up_next/list`; "remove" has its own endpoint; everything else goes
//! through `POST /up_next/sync` as timestamped changes. Shapes follow what the Pocket Casts web player sends (a reorder
//! is a "replace" of the whole queue, captured from the web player); the
//! action codes are the official Android app's (`UpNextChange.kt`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

const VERSION: u32 = 2;

const ACTION_PLAY_NOW: u32 = 1;
const ACTION_PLAY_NEXT: u32 = 2;
const ACTION_PLAY_LAST: u32 = 3;
const ACTION_REPLACE: u32 = 5;

/// One episode in the Up Next queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpNextEpisode {
    pub uuid: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// Podcast uuid.
    #[serde(default)]
    pub podcast: Option<String>,
    /// RFC 3339 timestamp.
    #[serde(default)]
    pub published: Option<String>,
}

/// Saved playback state for a queued episode (from `episodeSync`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UpNextProgress {
    /// Seconds.
    pub played_up_to: u64,
    /// Seconds.
    pub duration: Option<u64>,
}

/// The queue as the server reports it, current episode first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpNextList {
    pub server_modified: String,
    pub episodes: Vec<UpNextEpisode>,
    /// Saved positions by episode uuid.
    pub progress: HashMap<String, UpNextProgress>,
}

/// An edit to the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpNextChange {
    /// Make the episode the current one (top of the queue).
    PlayNow(UpNextEpisode),
    /// Put the episode right after the current one.
    PlayNext(UpNextEpisode),
    /// Put the episode at the end.
    PlayLast(UpNextEpisode),
    Remove(UpNextEpisode),
    /// Replace the whole queue, current episode first.
    Replace(Vec<UpNextEpisode>),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListRequest<'a> {
    model: &'static str,
    server_modified: &'a str,
    show_play_status: bool,
    version: u32,
}

impl<'a> ListRequest<'a> {
    pub(crate) fn new(server_modified: &'a str) -> Self {
        Self {
            model: "webplayer",
            server_modified,
            show_play_status: true,
            version: VERSION,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct RemoveRequest<'a> {
    uuids: Vec<&'a str>,
    version: u32,
}

impl<'a> RemoveRequest<'a> {
    pub(crate) fn new(uuids: Vec<&'a str>) -> Self {
        Self {
            uuids,
            version: VERSION,
        }
    }
}

/// Body of `POST /up_next/sync`, as the web player sends it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SyncRequest<'a> {
    version: u32,
    up_next: SyncChanges<'a>,
}

#[derive(Serialize)]
struct SyncChanges<'a> {
    changes: [SyncChange<'a>; 1],
}

#[derive(Serialize)]
struct SyncChange<'a> {
    action: u32,
    /// Milliseconds since the Unix epoch.
    modified: i64,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    episode: Option<&'a UpNextEpisode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    episodes: Option<&'a [UpNextEpisode]>,
}

impl<'a> SyncRequest<'a> {
    /// Make `episode` the current episode.
    pub(crate) fn play_now(episode: &'a UpNextEpisode, modified: i64) -> Self {
        Self::episode(ACTION_PLAY_NOW, episode, modified)
    }

    /// Put `episode` right after the current one.
    pub(crate) fn play_next(episode: &'a UpNextEpisode, modified: i64) -> Self {
        Self::episode(ACTION_PLAY_NEXT, episode, modified)
    }

    /// Put `episode` at the end.
    pub(crate) fn play_last(episode: &'a UpNextEpisode, modified: i64) -> Self {
        Self::episode(ACTION_PLAY_LAST, episode, modified)
    }

    fn episode(action: u32, episode: &'a UpNextEpisode, modified: i64) -> Self {
        Self::single(SyncChange {
            action,
            modified,
            episode: Some(episode),
            episodes: None,
        })
    }

    /// Replace the whole queue, current episode first.
    pub(crate) fn replace(episodes: &'a [UpNextEpisode], modified: i64) -> Self {
        Self::single(SyncChange {
            action: ACTION_REPLACE,
            modified,
            episode: None,
            episodes: Some(episodes),
        })
    }

    fn single(change: SyncChange<'a>) -> Self {
        Self {
            version: VERSION,
            up_next: SyncChanges { changes: [change] },
        }
    }
}

/// Parse a `/up_next/list` response. The queue is `episodes` at the top
/// level or under `up_next`; saved positions are in `episodeSync`.
pub(crate) fn parse_list(value: &Value) -> Option<UpNextList> {
    let episodes = value
        .get("episodes")
        .or_else(|| value.get("up_next").and_then(|q| q.get("episodes")))?;
    let episodes: Vec<UpNextEpisode> = match episodes {
        Value::Null => Vec::new(),
        v => serde_json::from_value(v.clone()).ok()?,
    };

    let progress = value
        .get("episodeSync")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let uuid = e.get("uuid")?.as_str()?.to_string();
            let played_up_to = as_u64(e.get("playedUpTo")).unwrap_or(0);
            let duration = as_u64(e.get("duration")).filter(|&d| d > 0);
            Some((
                uuid,
                UpNextProgress {
                    played_up_to,
                    duration,
                },
            ))
        })
        .collect();

    let server_modified = match value
        .get("serverModified")
        .or_else(|| value.get("up_next").and_then(|q| q.get("serverModified")))
    {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => "0".to_string(),
    };

    Some(UpNextList {
        server_modified,
        episodes,
        progress,
    })
}

/// Accepts numbers or numeric strings; negative values count as missing.
fn as_u64(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ep(uuid: &str) -> UpNextEpisode {
        UpNextEpisode {
            uuid: uuid.into(),
            title: Some(format!("T{uuid}")),
            url: Some(format!("https://x/{uuid}.mp3")),
            podcast: Some("pod".into()),
            published: Some("2026-12-01T00:00:00Z".into()),
        }
    }

    #[test]
    fn requests_match_the_web_player() {
        assert_eq!(
            serde_json::to_value(ListRequest::new("0")).unwrap(),
            json!({"model": "webplayer", "serverModified": "0", "showPlayStatus": true, "version": 2})
        );
        assert_eq!(
            serde_json::to_value(RemoveRequest::new(vec!["a", "b"])).unwrap(),
            json!({"uuids": ["a", "b"], "version": 2})
        );
    }

    #[test]
    fn sync_requests_match_the_web_player() {
        // Captured from the web player when dragging an episode up one place.
        let queue = [ep("now"), ep("b"), ep("a")];
        assert_eq!(
            serde_json::to_value(SyncRequest::replace(&queue, 1797562219634)).unwrap(),
            json!({
                "version": 2,
                "upNext": {"changes": [{
                    "action": 5,
                    "modified": 1797562219634_i64,
                    "episodes": [
                        {"uuid": "now", "title": "Tnow", "url": "https://x/now.mp3", "podcast": "pod", "published": "2026-12-01T00:00:00Z"},
                        {"uuid": "b", "title": "Tb", "url": "https://x/b.mp3", "podcast": "pod", "published": "2026-12-01T00:00:00Z"},
                        {"uuid": "a", "title": "Ta", "url": "https://x/a.mp3", "podcast": "pod", "published": "2026-12-01T00:00:00Z"}
                    ]
                }]}
            })
        );
        // A single-episode change carries the episode's fields inline.
        let episode = ep("a");
        for (action, request) in [
            (1, SyncRequest::play_now(&episode, 5)),
            (2, SyncRequest::play_next(&episode, 5)),
            (3, SyncRequest::play_last(&episode, 5)),
        ] {
            assert_eq!(
                serde_json::to_value(request).unwrap(),
                json!({
                    "version": 2,
                    "upNext": {"changes": [{
                        "action": action, "modified": 5, "uuid": "a", "title": "Ta",
                        "url": "https://x/a.mp3", "podcast": "pod", "published": "2026-12-01T00:00:00Z"
                    }]}
                })
            );
        }
    }

    #[test]
    fn parses_list_with_progress() {
        let list = parse_list(&json!({
            "serverModified": 1734000000000_i64,
            "episodes": [
                {"uuid": "a", "title": "A", "url": "https://x/a.mp3", "podcast": "p1", "published": "2026-12-01T00:00:00Z"},
                {"uuid": "b", "title": "B"}
            ],
            "episodeSync": [
                {"uuid": "a", "playedUpTo": 1805, "duration": 4831},
                {"uuid": "b", "duration": 1200},
                {"uuid": "c", "playedUpTo": -5}
            ]
        }))
        .unwrap();
        assert_eq!(list.server_modified, "1734000000000");
        let uuids: Vec<&str> = list.episodes.iter().map(|e| e.uuid.as_str()).collect();
        assert_eq!(uuids, ["a", "b"]);
        assert_eq!(list.episodes[1].podcast, None);
        assert_eq!(
            list.progress["a"],
            UpNextProgress {
                played_up_to: 1805,
                duration: Some(4831)
            }
        );
        assert_eq!(list.progress["b"].played_up_to, 0);
        assert_eq!(list.progress["c"].played_up_to, 0);
    }

    #[test]
    fn parses_nested_and_empty_lists() {
        let nested =
            parse_list(&json!({"up_next": {"episodes": [{"uuid": "a", "title": "A"}]}})).unwrap();
        assert_eq!(nested.episodes.len(), 1);
        assert!(
            parse_list(&json!({"episodes": []}))
                .unwrap()
                .episodes
                .is_empty()
        );
        assert!(
            parse_list(&json!({"episodes": null}))
                .unwrap()
                .episodes
                .is_empty()
        );
        // Not a queue at all.
        assert_eq!(parse_list(&json!({"unexpected": "shape"})), None);
        assert_eq!(parse_list(&json!({"episodes": {}})), None);
    }
}
