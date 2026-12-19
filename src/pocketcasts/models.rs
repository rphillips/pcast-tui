use std::fmt;

use serde::{Deserialize, Serialize};

use super::episodes::{Episode, PlayingStatus};

#[derive(Serialize)]
pub(crate) struct LoginRequest<'a> {
    pub email: &'a str,
    pub password: &'a str,
    pub scope: &'a str,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResponse {
    /// Bearer token used for authenticated requests.
    #[serde(alias = "accessToken")]
    pub token: String,
    pub uuid: String,
    #[serde(default)]
    pub email: Option<String>,
}

// Keep the token out of logs and panic messages.
impl fmt::Debug for LoginResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginResponse")
            .field("token", &"<redacted>")
            .field("uuid", &self.uuid)
            .field("email", &self.email)
            .finish()
    }
}

#[derive(Serialize)]
pub(crate) struct PodcastListRequest {
    pub v: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PodcastList {
    #[serde(default)]
    pub podcasts: Vec<Podcast>,
    #[serde(default)]
    pub folders: Vec<Folder>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Podcast {
    pub uuid: String,
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub episodes_sort_order: Option<i32>,
    #[serde(default)]
    pub auto_start_from: Option<i32>,
    #[serde(default)]
    pub auto_skip_last: Option<i32>,
    #[serde(default)]
    pub last_episode_published: Option<String>,
    #[serde(default)]
    pub last_episode_uuid: Option<String>,
    #[serde(default)]
    pub last_episode_playing_status: Option<i32>,
    #[serde(default)]
    pub last_episode_archived: Option<bool>,
    #[serde(default)]
    pub unplayed: Option<bool>,
    /// Empty string or absent when the podcast isn't in a folder.
    #[serde(default)]
    pub folder_uuid: Option<String>,
    #[serde(default)]
    pub sort_position: Option<i32>,
    #[serde(default)]
    pub date_added: Option<String>,
}

impl Podcast {
    pub fn folder_uuid(&self) -> Option<&str> {
        self.folder_uuid.as_deref().filter(|s| !s.is_empty())
    }

    /// Whether the latest episode is neither started, played nor archived.
    pub fn has_new_episode(&self) -> bool {
        let uuid = self.last_episode_uuid.as_deref().unwrap_or_default();
        let unplayed = match self.last_episode_playing_status {
            Some(status) => status < PlayingStatus::InProgress.to_server(),
            None => self.unplayed.unwrap_or(false),
        };
        !uuid.is_empty() && unplayed && self.last_episode_archived != Some(true)
    }

    /// Take over what a fetched list says about `episode`, if it's the latest
    /// one or newer.
    pub fn update_latest(&mut self, episode: &Episode) {
        let is_latest = self.last_episode_uuid.as_ref() == Some(&episode.uuid);
        if is_latest || episode.published > self.last_episode_published {
            self.last_episode_uuid = Some(episode.uuid.clone());
            self.last_episode_published = episode.published.clone();
            self.last_episode_archived = Some(episode.archived);
            self.set_latest_status(episode.status);
        }
    }

    pub fn set_latest_status(&mut self, status: PlayingStatus) {
        self.last_episode_playing_status = Some(status.to_server());
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub folder_uuid: String,
    pub name: String,
    #[serde(default)]
    pub color: Option<i32>,
    #[serde(default)]
    pub sort_position: Option<i32>,
    #[serde(default)]
    pub podcasts_sort_type: Option<i32>,
    #[serde(default)]
    pub date_added: Option<String>,
}

/// Error body returned by the API on failure.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApiErrorBody {
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub error_message_id: Option<String>,
}
