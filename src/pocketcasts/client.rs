use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware};
use serde::{Serialize, de::DeserializeOwned};

use super::auth::{Auth, Reauth};
use super::episodes::{
    self, ArchiveRequest, CatalogResponse, Episode, EpisodeImagesResponse, EpisodeProgressRequest,
    EpisodeRef, EpisodeSyncRequest, EpisodeSyncResponse, NewRelease, NewReleasesResponse,
    PlayingStatus, ShowNotesResponse,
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
    /// For podcasts and show notes, which are public.
    catalog_url: String,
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
        Self::with_urls(DEFAULT_BASE_URL, CATALOG_BASE_URL)
    }

    /// Use another server, such as one for tests, for everything but artwork.
    pub fn with_base_url(base_url: impl AsRef<str>) -> Result<Self> {
        Self::with_urls(base_url.as_ref(), base_url.as_ref())
    }

    fn with_urls(base_url: &str, catalog_url: &str) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()?;

        let base_url = base_url.trim_end_matches('/').to_string();
        let auth = Arc::new(Auth::new(http.clone(), &base_url));
        let api = ClientBuilder::new(http.clone())
            .with(Reauth(auth.clone()))
            .build();
        Ok(Self {
            http,
            api,
            auth,
            base_url,
            catalog_url: catalog_url.trim_end_matches('/').to_string(),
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
            let url = format!("{}/podcast/full/{podcast_uuid}", self.catalog_url);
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
        let url = format!("{}/episode/show_notes/{episode_uuid}", self.catalog_url);
        let resp = self.http.get(url).send().await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(String::new());
        }
        let notes: ShowNotesResponse = check(resp).await?.json().await?;
        Ok(notes.show_notes.unwrap_or_default())
    }

    /// Links to the images of a podcast's episodes, by episode uuid. They're
    /// on the publisher's servers, and many episodes have none.
    pub async fn episode_images(&self, podcast_uuid: &str) -> Result<HashMap<String, String>> {
        let url = format!("{}/mobile/show_notes/full/{podcast_uuid}", self.catalog_url);
        let resp = self.http.get(url).send().await?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(HashMap::new());
        }
        let episodes: EpisodeImagesResponse = check(resp).await?.json().await?;
        Ok(episodes.into_links())
    }

    /// Download an image from any server, unless it's larger than `limit`
    /// bytes.
    pub async fn download_image(&self, url: &str, limit: usize) -> Result<Vec<u8>> {
        let request = self.http.get(url).header(ACCEPT, "image/*");
        let mut resp = check(request.send().await?).await?;
        let mut image = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if image.len() + chunk.len() > limit {
                return Err(Error::TooLarge);
            }
            image.extend_from_slice(&chunk);
        }
        Ok(image)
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

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::pocketcasts::UpNextEpisode;
    use crate::test_server::{Request, Server};

    async fn start() -> (Arc<Server>, Client) {
        let server = Server::start().await;
        let client = Client::with_base_url(&server.url).unwrap();
        client.set_token("token").await.unwrap();
        (server, client)
    }

    /// The only request made, which must be for the user's account.
    fn account_request(server: &Server, path: &str) -> Value {
        let requests = server.take_requests();
        let [request] = requests.as_slice() else {
            panic!("expected one request: {requests:?}");
        };
        assert_eq!(request.to, format!("POST {path}"));
        assert_eq!(request.auth.as_deref(), Some("Bearer token"));
        request.body.clone()
    }

    #[tokio::test]
    async fn saves_progress_and_archives() {
        let (server, client) = start().await;
        server.reply("POST /sync/update_episode", 200, "{}");
        for (status, code) in [
            (PlayingStatus::NotPlayed, 1),
            (PlayingStatus::InProgress, 2),
            (PlayingStatus::Played, 3),
        ] {
            let saved = client.update_episode_progress("e", "p", 65, 3600, status);
            saved.await.unwrap();
            assert_eq!(
                account_request(&server, "/sync/update_episode"),
                json!({"uuid": "e", "podcast": "p", "position": 65, "duration": 3600, "status": code})
            );
        }

        server.reply("POST /sync/update_episodes_archive", 200, "{}");
        for archived in [true, false] {
            client.set_archived("e", "p", archived).await.unwrap();
            assert_eq!(
                account_request(&server, "/sync/update_episodes_archive"),
                json!({"episodes": [{"uuid": "e", "podcast": "p"}], "archive": archived})
            );
        }
    }

    #[tokio::test]
    async fn edits_up_next() {
        let (server, client) = start().await;
        server.reply("POST /up_next/sync", 200, "{}");
        server.reply("POST /up_next/remove", 200, "{}");
        let fields = json!({
            "uuid": "e", "title": "T", "url": "https://x/e.mp3",
            "podcast": "p", "published": "2026-12-01T00:00:00Z"
        });
        let episode: UpNextEpisode = serde_json::from_value(fields.clone()).unwrap();

        let before = now_millis();
        for (change, action) in [
            (UpNextChange::PlayNow(episode.clone()), 1),
            (UpNextChange::PlayNext(episode.clone()), 2),
            (UpNextChange::PlayLast(episode.clone()), 3),
            (UpNextChange::Replace(vec![episode.clone()]), 5),
        ] {
            client.update_up_next(&change).await.unwrap();
            let mut body = account_request(&server, "/up_next/sync");
            let modified = body["upNext"]["changes"][0]["modified"].take();
            let modified = modified.as_i64().unwrap();
            assert!((before..=now_millis()).contains(&modified), "{modified}");
            let mut expected = match action {
                5 => json!({"episodes": [fields]}),
                _ => fields.clone(),
            };
            expected["action"] = action.into();
            expected["modified"] = Value::Null;
            assert_eq!(
                body,
                json!({"version": 2, "upNext": {"changes": [expected]}})
            );
        }

        client
            .update_up_next(&UpNextChange::Remove(episode))
            .await
            .unwrap();
        assert_eq!(
            account_request(&server, "/up_next/remove"),
            json!({"uuids": ["e"], "version": 2})
        );
    }

    #[tokio::test]
    async fn reads_up_next_and_new_releases() {
        let (server, client) = start().await;
        server.reply(
            "POST /up_next/list",
            200,
            json!({"episodes": [{"uuid": "a"}, {"uuid": "b"}], "episodeSync": [{"uuid": "b", "playedUpTo": 9}]}),
        );
        let list = client.up_next().await.unwrap();
        assert_eq!(list.episodes[0].uuid, "a");
        assert_eq!(list.progress["b"].played_up_to, 9);
        let body = account_request(&server, "/up_next/list");
        assert_eq!(body["serverModified"], "0"); // all of it, not just changes

        server.reply("POST /up_next/list", 200, json!({"surprise": true}));
        client.up_next().await.unwrap(); // the first reply again
        let err = client.up_next().await.unwrap_err().to_string();
        assert!(err.contains("unrecognized"), "{err}");
        server.take_requests();

        server.reply(
            "POST /user/new_releases",
            200,
            json!({"episodes": [{"uuid": "e", "podcastUuid": "p", "title": "T"}]}),
        );
        let releases = client.new_releases().await.unwrap();
        assert_eq!(releases[0].podcast_uuid, "p");
        assert_eq!(account_request(&server, "/user/new_releases"), json!({}));
    }

    #[tokio::test]
    async fn episodes_combine_public_and_account_data() {
        let (server, client) = start().await;
        let (catalog, sync) = ("GET /podcast/full/p", "POST /user/podcast/episodes");
        server.reply(
            catalog,
            200,
            json!({"podcast": {"episodes": [{"uuid": "e", "title": "T", "duration": 60}]}}),
        );
        server.reply(
            sync,
            200,
            json!({"episodes": [{"uuid": "e", "isDeleted": true, "playingStatus": 3}]}),
        );
        let episodes = client.podcast_episodes("p").await.unwrap();
        assert_eq!(episodes.len(), 1);
        assert_eq!(episodes[0].title, "T");
        assert_eq!(episodes[0].status, PlayingStatus::Played);
        assert!(episodes[0].archived);

        // Only the account's server gets the token.
        let mut requests = server.take_requests();
        requests.sort_by(|a, b| a.to.cmp(&b.to));
        assert_eq!(
            requests,
            [
                Request {
                    to: catalog.into(),
                    auth: None,
                    body: Value::Null
                },
                Request {
                    to: sync.into(),
                    auth: Some("Bearer token".into()),
                    body: json!({"uuid": "p"})
                }
            ]
        );

        // Without the account's part, played episodes would look new.
        let (server, client) = start().await;
        server.reply(catalog, 200, json!({"podcast": {"episodes": []}}));
        server.reply(sync, 500, "problem");
        assert!(client.podcast_episodes("p").await.is_err());
    }

    #[tokio::test]
    async fn show_notes_are_fetched_without_the_token() {
        let (server, client) = start().await;
        let path = "GET /episode/show_notes/e";
        server.reply(path, 200, json!({"show_notes": "<p>Hi</p>"}));
        server.reply(path, 200, json!({"show_notes": null}));
        server.reply(path, 404, "");
        server.reply(path, 500, "problem");
        assert_eq!(client.show_notes("e").await.unwrap(), "<p>Hi</p>");
        // Having none isn't an error.
        assert_eq!(client.show_notes("e").await.unwrap(), "");
        assert_eq!(client.show_notes("e").await.unwrap(), "");
        assert!(client.show_notes("e").await.is_err());
        let requests = server.take_requests();
        assert_eq!(requests.len(), 4);
        assert!(requests.iter().all(|r| r.to == path && r.auth.is_none()));
    }

    #[tokio::test]
    async fn episode_images_are_fetched_without_the_token() {
        let (server, client) = start().await;
        let path = "GET /mobile/show_notes/full/p";
        let episodes = json!([
            {"uuid": "a", "image": format!("{}/a.jpg", server.url), "show_notes": "x"},
            {"uuid": "b"}, {"uuid": "c", "image": null}, {"uuid": "d", "image": ""}
        ]);
        server.reply(path, 200, json!({"podcast": {"episodes": episodes}}));
        server.reply(path, 404, "");
        server.reply(path, 500, "problem");
        let links = client.episode_images("p").await.unwrap();
        assert_eq!(links.len(), 1);
        assert!(client.episode_images("p").await.unwrap().is_empty());
        assert!(client.episode_images("p").await.is_err());

        server.reply("GET /a.jpg", 200, "0123456789");
        server.reply("GET /a.jpg", 404, "");
        let image = client.download_image(&links["a"], 10).await.unwrap();
        assert_eq!(image, b"0123456789");
        assert!(client.download_image(&links["a"], 10).await.is_err());
        server.reply("GET /b.jpg", 200, "0123456789");
        let url = format!("{}/b.jpg", server.url);
        let err = client.download_image(&url, 9).await.unwrap_err();
        assert!(matches!(err, Error::TooLarge));
        assert!(client.download_image("file:///etc/hosts", 9).await.is_err());
        assert!(server.take_requests().iter().all(|r| r.auth.is_none()));
    }

    #[tokio::test]
    async fn errors_say_what_went_wrong() {
        let (server, client) = start().await;
        let path = "POST /sync/update_episodes_archive";
        server.reply(path, 400, json!({"errorMessage": "No such episode"}));
        server.reply(path, 400, json!({"errorMessageId": "not_found"}));
        server.reply(path, 500, "plain text");
        server.reply(path, 503, "");
        for (code, text) in [
            (400, "No such episode"),
            (400, "not_found"),
            (500, "plain text"),
            (503, "Service Unavailable"),
        ] {
            let err = client.set_archived("e", "p", true).await.unwrap_err();
            let Error::Api { status, message } = &err else {
                panic!("{err:?}");
            };
            assert_eq!((status.as_u16(), message.as_str()), (code, text));
        }
        // It isn't sent again by itself.
        assert_eq!(server.take_requests().len(), 4);
    }
}
