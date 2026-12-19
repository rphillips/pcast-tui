use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware};
use serde::{Serialize, de::DeserializeOwned};

use super::auth::{Auth, Reauth};
use super::episodes::{
    self, ArchiveRequest, CatalogResponse, Episode, EpisodeProgressRequest, EpisodeRef,
    EpisodeSyncRequest, EpisodeSyncResponse, NewRelease, NewReleasesResponse, PlayingStatus,
    ShowNotesResponse,
};
use super::error::{Error, Result};
use super::models::{ApiErrorBody, LoginResponse, PodcastList, PodcastListRequest};
use super::up_next::{
    ListRequest, RemoveRequest, SyncRequest, UpNextChange, UpNextList, parse_list,
};

pub const DEFAULT_BASE_URL: &str = "https://api.pocketcasts.com";
/// Sent with every request, including audio downloads.
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";
const CATALOG_BASE_URL: &str = "https://podcast-api.pocketcasts.com";
const ARTWORK_BASE_URL: &str = "https://static.pocketcasts.com/discover/images";

/// Public URL of a podcast's square cover art.
pub fn artwork_url(uuid: &str, size: u32) -> String {
    format!("{ARTWORK_BASE_URL}/{size}/{uuid}.jpg")
}

pub struct Client {
    /// For public files, which mustn't be sent the user's token.
    http: reqwest::Client,
    /// For the user's account: adds the token, and renews it when it expires.
    api: ClientWithMiddleware,
    pub(super) auth: Arc<Auth>,
    base_url: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub fn new() -> Result<Self> {
        Self::with_base_url(DEFAULT_BASE_URL)
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()?;

        let base_url = base_url.into().trim_end_matches('/').to_string();
        let auth = Arc::new(Auth::new(http.clone(), &base_url));
        let api = ClientBuilder::new(http.clone())
            .with(Reauth(auth.clone()))
            .build();
        Ok(Self {
            http,
            api,
            auth,
            base_url,
        })
    }

    /// Reuse a previously obtained bearer token instead of logging in. It
    /// can't be renewed when it expires.
    pub async fn set_token(&self, token: &str) -> Result<()> {
        self.auth.set_token(token).await
    }

    pub async fn is_authenticated(&self) -> bool {
        self.auth.has_token().await
    }

    /// Log in with email/password. On success the token is stored on the
    /// client and used for subsequent requests. The credentials are kept in
    /// memory to log in again when the token expires.
    pub async fn login(&self, email: &str, password: &str) -> Result<LoginResponse> {
        self.auth.login(email, password).await
    }

    /// Fetch all subscribed podcasts (and the user's folders).
    pub async fn subscribed_podcasts(&self) -> Result<PodcastList> {
        self.post("/user/podcast/list", &PodcastListRequest { v: 1 })
            .await
    }

    /// Download a podcast's cover art as JPEG bytes. `size` is the edge
    /// length in pixels; common sizes are 130, 280, 400 and 680.
    pub async fn podcast_artwork(&self, uuid: &str, size: u32) -> Result<Vec<u8>> {
        let resp = self.http.get(artwork_url(uuid, size)).send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(Error::Api {
                status,
                message: format!("artwork not available for {uuid}"),
            });
        }
        Ok(resp.bytes().await?.to_vec())
    }

    /// All episodes of a podcast, newest first, with the user's archived and
    /// played state. Includes archived episodes; filter on `Episode::archived`.
    pub async fn podcast_episodes(&self, podcast_uuid: &str) -> Result<Vec<Episode>> {
        let catalog = async {
            let url = format!("{CATALOG_BASE_URL}/podcast/full/{podcast_uuid}");
            let resp = check(self.http.get(url).send().await?).await?;
            Ok::<CatalogResponse, Error>(resp.json().await?)
        };
        let sync_req = EpisodeSyncRequest { uuid: podcast_uuid };
        let sync = self.post::<_, EpisodeSyncResponse>("/user/podcast/episodes", &sync_req);
        let (catalog, sync) = tokio::try_join!(catalog, sync)?;
        Ok(episodes::merge(catalog.podcast.episodes, sync.episodes))
    }

    /// Recent episodes of all subscribed podcasts, newest first.
    pub async fn new_releases(&self) -> Result<Vec<NewRelease>> {
        let response: NewReleasesResponse = self
            .post("/user/new_releases", &serde_json::json!({}))
            .await?;
        Ok(response.into_releases())
    }

    /// An episode's show notes, as HTML; empty if it has none.
    pub async fn show_notes(&self, episode_uuid: &str) -> Result<String> {
        let url = format!("{CATALOG_BASE_URL}/episode/show_notes/{episode_uuid}");
        let resp = self.http.get(url).send().await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(String::new());
        }
        let notes: ShowNotesResponse = check(resp).await?.json().await?;
        Ok(notes.show_notes.unwrap_or_default())
    }

    /// Save an episode's playback position (seconds) and played status to
    /// the user's account, as the official apps do while playing.
    pub async fn update_episode_progress(
        &self,
        episode_uuid: &str,
        podcast_uuid: &str,
        position: u64,
        duration: u64,
        status: PlayingStatus,
    ) -> Result<()> {
        let body = EpisodeProgressRequest {
            uuid: episode_uuid,
            podcast: podcast_uuid,
            position,
            duration,
            status: status.to_server(),
        };
        // The response body carries nothing the apps use; only success matters.
        self.send_post("/sync/update_episode", &body).await?;
        Ok(())
    }

    /// Archive an episode, or unarchive it.
    pub async fn set_archived(
        &self,
        episode_uuid: &str,
        podcast_uuid: &str,
        archived: bool,
    ) -> Result<()> {
        let body = ArchiveRequest {
            episodes: [EpisodeRef {
                uuid: episode_uuid,
                podcast: podcast_uuid,
            }],
            archive: archived,
        };
        self.send_post("/sync/update_episodes_archive", &body)
            .await?;
        Ok(())
    }

    /// The Up Next queue, current episode first, with saved positions.
    pub async fn up_next(&self) -> Result<UpNextList> {
        let value: serde_json::Value = self.post("/up_next/list", &ListRequest::new("0")).await?;
        parse_list(&value).ok_or_else(|| Error::Api {
            status: StatusCode::OK,
            message: "unrecognized Up Next response".into(),
        })
    }

    /// Apply one edit to the Up Next queue.
    pub async fn update_up_next(&self, change: &UpNextChange) -> Result<()> {
        match change {
            UpNextChange::PlayNow(episode) => {
                let body = SyncRequest::play_now(episode, now_millis());
                self.send_post("/up_next/sync", &body).await?;
            }
            UpNextChange::PlayNext(episode) => {
                let body = SyncRequest::play_next(episode, now_millis());
                self.send_post("/up_next/sync", &body).await?;
            }
            UpNextChange::PlayLast(episode) => {
                let body = SyncRequest::play_last(episode, now_millis());
                self.send_post("/up_next/sync", &body).await?;
            }
            UpNextChange::Remove(episode) => {
                let body = RemoveRequest::new(vec![episode.uuid.as_str()]);
                self.send_post("/up_next/remove", &body).await?;
            }
            UpNextChange::Replace(episodes) => {
                let body = SyncRequest::replace(episodes, now_millis());
                self.send_post("/up_next/sync", &body).await?;
            }
        }
        Ok(())
    }

    async fn post<B, R>(&self, path: &str, body: &B) -> Result<R>
    where
        B: Serialize + ?Sized,
        R: DeserializeOwned,
    {
        Ok(self.send_post(path, body).await?.json().await?)
    }

    /// Send a request to the user's account.
    async fn send_post<B>(&self, path: &str, body: &B) -> Result<reqwest::Response>
    where
        B: Serialize + ?Sized,
    {
        let url = format!("{}{path}", self.base_url);
        check(self.api.post(url).json(body).send().await?).await
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Turn a non-success response into `Error::Api`, using the API's error
/// message when there is one.
pub(super) async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }

    let text = resp.text().await.unwrap_or_default();
    let message = serde_json::from_str::<ApiErrorBody>(&text)
        .ok()
        .and_then(|b| b.error_message.or(b.error_message_id))
        .unwrap_or_else(|| {
            if text.is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("unknown error")
                    .to_string()
            } else {
                text
            }
        });

    Err(Error::Api { status, message })
}
