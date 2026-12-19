//! Images of single episodes, shown instead of the podcast's cover. They're
//! fetched for the episode on screen only: first the links to the images of
//! all the podcast's episodes, then the image itself.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ratatui::layout::Size;
use ratatui_image::{picker::Picker, protocol::Protocol};

use super::{App, Art};
use crate::artwork;
use pcast_tui::pocketcasts::Client;

/// How long an episode has to stay selected for its image to be fetched.
const DELAY: Duration = Duration::from_millis(200);
/// How many images to keep in memory.
const KEPT: usize = 20;

pub(super) struct EpisodeArt {
    enabled: bool,
    /// The podcast and episode whose image has a place on screen, as of the
    /// last render.
    on_screen: Option<(String, String)>,
    /// Links to images by episode uuid, for each podcast by uuid.
    links: HashMap<String, HashMap<String, String>>,
    /// Images by episode uuid, last shown at the end. `None` if it couldn't
    /// be loaded.
    images: Vec<(String, Option<Protocol>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ArtFetch {
    /// The links for a podcast.
    Links(String),
    Image {
        episode_uuid: String,
        url: String,
    },
}

pub(super) enum ArtFetched {
    Links(String, HashMap<String, String>),
    Image(String, Option<Protocol>),
}

/// Fetch links or an image. Failures only mean that the podcast's cover is
/// shown, so they aren't reported.
pub(super) async fn fetch(
    client: &Client,
    picker: Arc<Picker>,
    size: Size,
    fetch: ArtFetch,
) -> ArtFetched {
    match fetch {
        ArtFetch::Links(podcast_uuid) => {
            let links = client.episode_images(&podcast_uuid).await;
            ArtFetched::Links(podcast_uuid, links.unwrap_or_default())
        }
        ArtFetch::Image { episode_uuid, url } => {
            tokio::time::sleep(DELAY).await;
            let image = artwork::load_episode(client, picker, size, &episode_uuid, &url).await;
            ArtFetched::Image(episode_uuid, image.ok())
        }
    }
}

impl EpisodeArt {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            on_screen: None,
            links: HashMap::new(),
            images: Vec::new(),
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Called at the start of each render, which then calls `show` if there's
    /// a place for an episode's image.
    pub(super) fn clear(&mut self) {
        self.on_screen = None;
    }

    pub(super) fn show(&mut self, podcast_uuid: &str, episode_uuid: &str) {
        // Uploaded files have no podcast.
        if self.enabled && !podcast_uuid.is_empty() {
            self.on_screen = Some((podcast_uuid.into(), episode_uuid.into()));
        }
    }

    /// What to fetch for the episode on screen, if it isn't here yet.
    pub(super) fn missing(&mut self) -> Option<ArtFetch> {
        let (podcast, episode) = self.on_screen.as_ref()?;
        if let Some(at) = self.images.iter().position(|(uuid, _)| uuid == episode) {
            self.images[at..].rotate_left(1);
            return None;
        }
        match self.links.get(podcast) {
            None => Some(ArtFetch::Links(podcast.clone())),
            Some(links) => links.get(episode).map(|url| ArtFetch::Image {
                episode_uuid: episode.clone(),
                url: url.clone(),
            }),
        }
    }

    pub(super) fn apply(&mut self, fetched: ArtFetched) {
        match fetched {
            ArtFetched::Links(podcast, links) => {
                self.links.insert(podcast, links);
            }
            ArtFetched::Image(episode, image) => {
                self.images.retain(|(uuid, _)| *uuid != episode);
                self.images.push((episode, image));
                let excess = self.images.len().saturating_sub(KEPT);
                self.images.drain(..excess);
            }
        }
    }

    /// Look for new images of a podcast's episodes, and try those that
    /// failed again.
    pub(super) fn refresh(&mut self, podcast_uuid: &str) {
        self.links.remove(podcast_uuid);
        self.images.retain(|(_, image)| image.is_some());
    }
}

impl App {
    /// Whether to show images of single episodes.
    pub fn with_episode_images(mut self, enabled: bool) -> Self {
        self.episode_art = EpisodeArt::new(enabled);
        self
    }

    /// The episode's own image or, without one, the podcast's cover.
    pub(super) fn episode_image(
        &self,
        podcast_uuid: &str,
        episode_uuid: &str,
    ) -> Option<&Protocol> {
        let mut images = self.episode_art.images.iter();
        let own = images.find(|(uuid, _)| uuid == episode_uuid);
        own.and_then(|(_, image)| image.as_ref())
            .or_else(|| self.podcast_cover(podcast_uuid))
    }

    fn podcast_cover(&self, podcast_uuid: &str) -> Option<&Protocol> {
        let &i = self.podcast_index.get(podcast_uuid)?;
        match &self.podcasts[i].art {
            Art::Ready(cover) => Some(&cover.plain),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(uuid: usize) -> ArtFetched {
        ArtFetched::Image(uuid.to_string(), None)
    }

    #[test]
    fn keeps_the_images_shown_last() {
        let mut art = EpisodeArt::new(true);
        (0..KEPT).for_each(|i| art.apply(image(i)));
        art.show("p", "0");
        assert_eq!(art.missing(), None);
        art.apply(image(KEPT));
        assert_eq!(art.images.len(), KEPT);
        let kept = |uuid: &str| art.images.iter().any(|(u, _)| u == uuid);
        assert!(kept("0") && !kept("1") && kept("2"));
    }

    #[tokio::test]
    async fn failures_are_not_retried() {
        let server = crate::test_server::Server::start().await;
        let client = Client::with_base_url(&server.url).unwrap();
        let picker = Arc::new(Picker::halfblocks());
        let mut art = EpisodeArt::new(true);
        art.show("p", "e");
        // Neither can be fetched from there.
        let links = art.missing().unwrap();
        assert_eq!(links, ArtFetch::Links("p".into()));
        art.apply(fetch(&client, picker.clone(), Size::new(20, 10), links).await);
        assert_eq!(art.missing(), None);

        art.refresh("p");
        let url = format!("{}/e", server.url);
        let links = HashMap::from([("e".to_string(), url.clone())]);
        art.apply(ArtFetched::Links("p".into(), links));
        let image = art.missing().unwrap();
        let episode_uuid = "e".to_string();
        assert_eq!(image, ArtFetch::Image { episode_uuid, url });
        art.apply(fetch(&client, picker, Size::new(20, 10), image).await);
        assert_eq!(art.missing(), None);
        assert_eq!(server.take_requests().len(), 2);

        // Until refreshed.
        art.refresh("p");
        assert_eq!(art.missing(), Some(ArtFetch::Links("p".into())));
    }
}
