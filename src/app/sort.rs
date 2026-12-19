//! Sorting (`s` for the next order, `S` to reverse it) of the cover grid,
//! episode lists and New Releases.
//!
//! Fetched lists keep the order they came in; what's sorted are the indices
//! that say what to show where. The choices last until the app quits.

use std::cmp::Reverse;

use super::{App, EpisodeLoad, Item, sort_key};
use pcast_tui::pocketcasts::Episode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum GridBy {
    /// As arranged by the user in Pocket Casts.
    #[default]
    Position,
    Name,
    LatestEpisode,
    Added,
}

/// The order of podcasts and folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct GridSort {
    by: GridBy,
    reversed: bool,
}

impl GridSort {
    fn change(&mut self, reverse: bool) {
        if reverse {
            // There's no use for the user's own order backwards.
            self.reversed = self.by != GridBy::Position && !self.reversed;
            return;
        }
        self.reversed = false;
        self.by = match self.by {
            GridBy::Position => GridBy::Name,
            GridBy::Name => GridBy::LatestEpisode,
            GridBy::LatestEpisode => GridBy::Added,
            GridBy::Added => GridBy::Position,
        };
    }

    /// `None` for the user's own order.
    pub fn label(self) -> Option<&'static str> {
        Some(match (self.by, self.reversed) {
            (GridBy::Position, _) => return None,
            (GridBy::Name, false) => "name A–Z",
            (GridBy::Name, true) => "name Z–A",
            (GridBy::LatestEpisode, false) => "latest episode first",
            (GridBy::LatestEpisode, true) => "latest episode last",
            (GridBy::Added, false) => "newly added first",
            (GridBy::Added, true) => "newly added last",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EpisodeBy {
    #[default]
    Date,
    Length,
    /// The episode's, or in New Releases the podcast's.
    Title,
}

/// The order of a list of episodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct EpisodeSort {
    by: EpisodeBy,
    reversed: bool,
}

impl EpisodeSort {
    /// The order saved for a podcast in Pocket Casts.
    fn from_server(order: Option<i32>) -> Self {
        let (by, reversed) = match order {
            Some(0) => (EpisodeBy::Title, false),
            Some(1) => (EpisodeBy::Title, true),
            Some(2) => (EpisodeBy::Date, true),
            Some(4) => (EpisodeBy::Length, true),
            Some(5) => (EpisodeBy::Length, false),
            // 3, or something new.
            _ => (EpisodeBy::Date, false),
        };
        Self { by, reversed }
    }

    fn change(&mut self, reverse: bool) {
        if reverse {
            self.reversed = !self.reversed;
            return;
        }
        // Oldest first is common enough to be a step of its own.
        (self.by, self.reversed) = match (self.by, self.reversed) {
            (EpisodeBy::Date, false) => (EpisodeBy::Date, true),
            (EpisodeBy::Date, true) => (EpisodeBy::Length, false),
            (EpisodeBy::Length, _) => (EpisodeBy::Title, false),
            (EpisodeBy::Title, _) => (EpisodeBy::Date, false),
        };
    }

    /// `title` is what the titles are of.
    pub fn label(self, title: &str) -> String {
        match (self.by, self.reversed) {
            (EpisodeBy::Date, false) => "newest first".into(),
            (EpisodeBy::Date, true) => "oldest first".into(),
            (EpisodeBy::Length, false) => "longest first".into(),
            (EpisodeBy::Length, true) => "shortest first".into(),
            (EpisodeBy::Title, false) => format!("{title} A–Z"),
            (EpisodeBy::Title, true) => format!("{title} Z–A"),
        }
    }

    /// The indices of `episodes`, each given with its title, in this order.
    fn order<'a>(self, episodes: impl Iterator<Item = (&'a Episode, &'a str)>) -> Vec<usize> {
        let episodes: Vec<_> = episodes.collect();
        let mut order: Vec<usize> = (0..episodes.len()).collect();
        let published = |&i: &usize| episodes[i].0.published.as_deref();
        // Newest first among equals.
        sort_by(&mut order, true, published);
        match self.by {
            EpisodeBy::Date => sort_by(&mut order, !self.reversed, published),
            EpisodeBy::Length => {
                sort_by(&mut order, !self.reversed, |&i| episodes[i].0.duration);
            }
            EpisodeBy::Title => {
                sort_by(&mut order, self.reversed, |&i| {
                    Some(name_key(episodes[i].1))
                });
            }
        }
        order
    }
}

/// Sort, with items that have no key last either way. Equal ones stay in the
/// order they're in.
fn sort_by<T, K: Ord>(items: &mut [T], descending: bool, key: impl Fn(&T) -> Option<K>) {
    if descending {
        items.sort_by_cached_key(|item| {
            let key = key(item);
            (key.is_none(), key.map(Reverse))
        });
    } else {
        items.sort_by_cached_key(|item| {
            let key = key(item);
            (key.is_none(), key)
        });
    }
}

/// Like Pocket Casts, skip a leading "The".
fn name_key(name: &str) -> String {
    let name = name.trim().to_lowercase();
    match name.strip_prefix("the ") {
        Some(rest) => rest.trim_start().to_string(),
        None => name,
    }
}

impl App {
    /// Change the order of the cover grid, inside folders too.
    pub(super) fn change_grid_sort(&mut self, reverse: bool) {
        let selected = self.selected_item();
        self.grid_sort.change(reverse);
        self.sort_grid();

        // Keep the same items selected, here and in the grid to go back to.
        let place = |items: &[Item], item| items.iter().position(|&i| Some(i) == item);
        if let Some(position) = place(self.items(), selected) {
            self.cursor.selected = position;
        }
        if let Some((folder, root_cursor)) = &mut self.open_folder
            && let Some(position) = place(&self.root, Some(Item::Folder(*folder)))
        {
            root_cursor.selected = position;
        }
    }

    pub(super) fn sort_grid(&mut self) {
        for f in 0..self.folders.len() {
            let mut items = std::mem::take(&mut self.folders[f].items);
            self.sort_items(&mut items);
            self.folders[f].items = items;
        }
        let mut root = std::mem::take(&mut self.root);
        self.sort_items(&mut root);
        self.root = root;
    }

    fn sort_items(&self, items: &mut [Item]) {
        let name = |item: &Item| match *item {
            Item::Podcast(i) => self.podcasts[i].podcast.title.as_str(),
            Item::Folder(f) => self.folders[f].folder.name.as_str(),
        };
        items.sort_by_cached_key(|item| {
            let position = match *item {
                Item::Podcast(i) => self.podcasts[i].podcast.sort_position,
                Item::Folder(f) => self.folders[f].folder.sort_position,
            };
            sort_key(position, name(item))
        });
        let GridSort { by, reversed } = self.grid_sort;
        match by {
            GridBy::Position => {}
            GridBy::Name => sort_by(items, reversed, |item| Some(name_key(name(item)))),
            GridBy::LatestEpisode => sort_by(items, !reversed, |item| self.latest_episode(*item)),
            GridBy::Added => sort_by(items, !reversed, |item| {
                let added = match *item {
                    Item::Podcast(i) => &self.podcasts[i].podcast.date_added,
                    Item::Folder(f) => &self.folders[f].folder.date_added,
                };
                added.as_deref().filter(|date| !date.is_empty())
            }),
        }
    }

    /// When a podcast, or any in a folder, last had a new episode. Like the
    /// other dates, it's in RFC 3339 format and UTC, so sorts as text.
    fn latest_episode(&self, item: Item) -> Option<&str> {
        match item {
            Item::Podcast(i) => {
                let published = self.podcasts[i].podcast.last_episode_published.as_deref();
                published.filter(|date| !date.is_empty())
            }
            Item::Folder(f) => {
                let items = self.folders[f].items.iter();
                items.filter_map(|&item| self.latest_episode(item)).max()
            }
        }
    }

    /// The order of a podcast's episodes.
    pub(super) fn episode_sort(&self, podcast: usize) -> EpisodeSort {
        let podcast = &self.podcasts[podcast].podcast;
        let chosen = self.episode_sorts.get(&podcast.uuid).copied();
        chosen.unwrap_or_else(|| EpisodeSort::from_server(podcast.episodes_sort_order))
    }

    /// Change the order of the episode list on screen.
    pub(super) fn change_episode_sort(&mut self, reverse: bool) {
        let Some(screen) = &self.episode_screen else {
            return;
        };
        let podcast = screen.podcast;
        let selected = self.selected_episode().map(|e| e.uuid.clone());
        let mut sort = self.episode_sort(podcast);
        sort.change(reverse);
        let uuid = self.podcasts[podcast].podcast.uuid.clone();
        self.episode_sorts.insert(uuid, sort);
        self.sort_episodes();

        let visible = self.visible_episodes();
        let position = visible
            .iter()
            .position(|e| Some(&e.uuid) == selected.as_ref());
        if let (Some(screen), Some(position)) = (&mut self.episode_screen, position) {
            screen.selected = position;
        }
    }

    /// Put the episode list on screen in order, after it or the order changed.
    pub(super) fn sort_episodes(&mut self) {
        let Some(screen) = &self.episode_screen else {
            return;
        };
        let order = match self.episodes_for(screen.podcast) {
            Some(EpisodeLoad::Loaded(episodes)) => self
                .episode_sort(screen.podcast)
                .order(episodes.iter().map(|e| (e, e.title.as_str()))),
            _ => Vec::new(),
        };
        if let Some(screen) = &mut self.episode_screen {
            screen.order = order;
        }
    }

    pub(super) fn change_release_sort(&mut self, reverse: bool) {
        let selected = self.selected_release().map(|r| r.episode.uuid.clone());
        self.new_releases.sort.change(reverse);
        self.sort_releases();
        self.select_release(selected.as_deref());
    }

    /// Put New Releases in order, after the list or the order changed.
    pub(super) fn sort_releases(&mut self) {
        let list = self.new_releases.list.iter().flatten();
        let releases = list.map(|r| (&r.episode, r.podcast_title.as_str()));
        self.new_releases.order = self.new_releases.sort.order(releases);
    }
}
