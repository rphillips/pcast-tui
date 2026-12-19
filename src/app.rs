//! Ratatui front end: a scrollable grid of podcast cover art, with folders,
//! a per-podcast episode list, and the Up Next queue.

mod archive;
mod episode_art;
mod episodes;
mod help;
mod info;
mod new_releases;
mod notes;
mod playback;
#[cfg(test)]
mod sending_tests;
mod sort;
mod up_next;

use std::collections::HashMap;
use std::sync::Arc;

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Flex, Layout, Rect, Size},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
};
use ratatui_image::{Image, picker::Picker, protocol::Protocol};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;

use crate::artwork::{Cover, FOLDER_COVERS, Job, Loaded, Target};
use crate::player::{self, AudioBackend, BackendKind, PlayerEvent, Speed};
use archive::{Archive, archive_worker, send_archive};
use episode_art::{ArtFetch, EpisodeArt};
use help::HelpScreen;
use info::{InfoScreen, Notes, NotesLoaded};
use new_releases::NewReleases;
use pcast_tui::pocketcasts::{Client, Episode, Folder, Podcast, UpNextChange, UpNextProgress};
use playback::{NowPlaying, PlayerRequest, ProgressUpdate};
use sort::{EpisodeSort, GridSort};
use up_next::{UpNextScreen, UpNextState, UpNextSynced};

/// Width of the cover art in terminal columns.
pub const ART_COLS: u16 = 20;
/// Horizontal gap between tiles.
const GAP: u16 = 1;
const FOLDER_COLOR: Color = Color::Cyan;

enum Art {
    Loading,
    Ready(Cover),
    Failed,
}

struct PodcastEntry {
    podcast: Podcast,
    art: Art,
}

struct FolderEntry {
    folder: Folder,
    /// Podcasts in this folder, in display order.
    items: Vec<Item>,
    art: Art,
}

/// One tile in a grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Podcast(usize),
    Folder(usize),
}

/// A podcast's episodes, fetched on demand and kept for the session.
enum EpisodeLoad {
    Loading,
    Loaded(Vec<Episode>),
    Failed(String),
}

struct EpisodesLoaded {
    podcast_uuid: String,
    result: Result<Vec<Episode>, String>,
}

/// The episode list screen for one podcast.
struct EpisodeScreen {
    podcast: usize,
    show_archived: bool,
    /// Indices into the podcast's episodes, in the order shown.
    order: Vec<usize>,
    /// Index into the currently visible (filtered) episodes.
    selected: usize,
    /// Table scroll offset and page height from the last render.
    offset: usize,
    page: usize,
}

/// Selection and scroll position within one grid.
#[derive(Debug, Clone, Copy, Default)]
struct Cursor {
    selected: usize,
    scroll_row: usize,
}

pub struct App {
    podcasts: Vec<PodcastEntry>,
    folders: Vec<FolderEntry>,
    /// Top level: folders plus podcasts that aren't in a folder.
    root: Vec<Item>,
    /// The folder being viewed, and the root cursor to restore on leaving it.
    open_folder: Option<(usize, Cursor)>,
    cursor: Cursor,
    grid_sort: GridSort,
    /// Subscribed podcasts by uuid.
    podcast_index: HashMap<String, usize>,
    /// The podcast whose episodes are on screen, if any.
    episode_screen: Option<EpisodeScreen>,
    /// Episode lists by podcast uuid (including unsubscribed podcasts that
    /// appear in Up Next).
    episodes: HashMap<String, EpisodeLoad>,
    /// Orders chosen for episode lists, by podcast uuid.
    episode_sorts: HashMap<String, EpisodeSort>,
    /// Podcasts (by uuid) whose episodes the run loop should fetch.
    pending_fetches: Vec<String>,
    new_releases: NewReleases,
    archive: Archive,
    up_next: UpNextState,
    up_next_screen: Option<UpNextScreen>,
    /// The episode page, shown over the list it was opened from.
    info: Option<InfoScreen>,
    /// Show notes by episode uuid.
    notes: HashMap<String, Notes>,
    /// Episodes (by uuid) whose show notes the run loop should fetch.
    pending_notes: Vec<String>,
    /// Images of single episodes.
    episode_art: EpisodeArt,
    /// The shortcuts of the view above, shown in its place.
    help: Option<HelpScreen>,
    /// Up Next edits for the run loop to send.
    up_next_changes: Vec<UpNextChange>,
    /// Ask the server for the queue even without changes (startup, `r`).
    up_next_refresh: bool,
    /// Id of the newest Up Next sync sent.
    up_next_last_request: u64,
    /// Why the last Up Next sync failed, until one succeeds.
    up_next_error: Option<String>,
    /// Saved positions of queued episodes, from the last Up Next read.
    up_next_progress: HashMap<String, UpNextProgress>,
    now_playing: Option<NowPlaying>,
    speed: Speed,
    /// Player commands for the run loop to carry out.
    player_requests: Vec<PlayerRequest>,
    /// Progress to save to Pocket Casts, for the run loop to send.
    progress_updates: Vec<ProgressUpdate>,
    /// Why the last progress save failed, until one succeeds.
    sync_error: Option<String>,
    /// Whether podcasts with a new episode are marked.
    badges: bool,
    /// Size of the cover art area inside each tile, in cells.
    art_size: Size,
    /// Grid geometry from the last render, used for navigation.
    grid_cols: usize,
    visible_rows: usize,
    art_loaded: usize,
    art_total: usize,
    running: bool,
}

/// How long quitting waits for the final progress save.
const QUIT_SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

async fn send_progress(client: &Client, update: &ProgressUpdate) -> Result<(), String> {
    client
        .update_episode_progress(
            &update.episode_uuid,
            &update.podcast_uuid,
            update.position,
            update.duration,
            update.status,
        )
        .await
        .map_err(|e| e.to_string())
}

/// Send Up Next edits one batch at a time, in order, re-reading the queue
/// after each batch.
async fn up_next_worker(
    client: Arc<Client>,
    mut requests: UnboundedReceiver<(u64, Vec<UpNextChange>)>,
    results: mpsc::UnboundedSender<UpNextSynced>,
) {
    while let Some((id, changes)) = requests.recv().await {
        let mut error = None;
        for change in &changes {
            if let Err(err) = client.update_up_next(change).await {
                error.get_or_insert(err.to_string());
            }
        }
        let list = match client.up_next().await {
            Ok(list) => Some(list),
            Err(err) => {
                error.get_or_insert(err.to_string());
                None
            }
        };
        if results.send(UpNextSynced { id, list, error }).is_err() {
            break;
        }
    }
}

/// Move the selection in a list for the usual keys. Returns whether `key` was
/// one of them.
fn move_in_list(key: KeyCode, selected: &mut usize, page: usize, last: usize) -> bool {
    let page = page.max(1);
    *selected = match key {
        KeyCode::Up | KeyCode::Char('k') => selected.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => (*selected + 1).min(last),
        KeyCode::PageUp => selected.saturating_sub(page),
        KeyCode::PageDown => (*selected + page).min(last),
        KeyCode::Home | KeyCode::Char('g') => 0,
        KeyCode::End | KeyCode::Char('G') => last,
        _ => return false,
    };
    true
}

/// Draw artwork, centered if it isn't perfectly square.
fn render_art(f: &mut Frame, area: Rect, art: &Protocol) {
    let size = art.size();
    let x = area.x + area.width.saturating_sub(size.width) / 2;
    let y = area.y + area.height.saturating_sub(size.height) / 2;
    let rect = Rect::new(x, y, size.width, size.height).intersection(area);
    f.render_widget(Image::new(art), rect);
}

/// Room kept in the footer for what's selected.
const INFO_WIDTH: u16 = 28;

/// The longest help text that leaves room in the footer for what's selected,
/// and its width. All of them mention `?`, which shows the rest.
fn fitting_help(area: Rect, texts: &[&str]) -> (String, u16) {
    let width = |text: &str| text.chars().count() as u16;
    let help = texts
        .iter()
        .map(|text| format!("{text}· ? help "))
        .find(|text| area.width >= width(text) + INFO_WIDTH)
        .unwrap_or_else(|| " ? help ".into());
    let width = width(&help);
    (help, width)
}

/// Number of rows that makes `ART_COLS` columns square in pixels.
pub fn art_size(font_width: u16, font_height: u16) -> Size {
    let px = f32::from(ART_COLS) * f32::from(font_width.max(1));
    let rows = (px / f32::from(font_height.max(1))).round() as u16;
    Size::new(ART_COLS, rows.max(1))
}

fn sort_key(position: Option<i32>, name: &str) -> (i32, String) {
    (position.unwrap_or(i32::MAX), name.to_lowercase())
}

impl App {
    pub fn new(podcasts: Vec<Podcast>, folders: Vec<Folder>, art_size: Size) -> Self {
        let folder_index: HashMap<String, usize> = folders
            .iter()
            .enumerate()
            .map(|(i, f)| (f.folder_uuid.clone(), i))
            .collect();

        let mut folders: Vec<FolderEntry> = folders
            .into_iter()
            .map(|folder| FolderEntry {
                folder,
                items: Vec::new(),
                art: Art::Loading,
            })
            .collect();

        let mut root = Vec::new();
        for (i, podcast) in podcasts.iter().enumerate() {
            // A podcast pointing at an unknown folder is shown at the top level.
            match podcast.folder_uuid().and_then(|id| folder_index.get(id)) {
                Some(&f) => folders[f].items.push(Item::Podcast(i)),
                None => root.push(Item::Podcast(i)),
            }
        }
        root.extend((0..folders.len()).map(Item::Folder));

        // An empty folder has no collage to load.
        for folder in &mut folders {
            if folder.items.is_empty() {
                folder.art = Art::Failed;
            }
        }

        let podcast_index: HashMap<String, usize> = podcasts
            .iter()
            .enumerate()
            .map(|(i, p)| (p.uuid.clone(), i))
            .collect();

        let podcasts: Vec<PodcastEntry> = podcasts
            .into_iter()
            .map(|podcast| PodcastEntry {
                podcast,
                art: Art::Loading,
            })
            .collect();

        let mut app = Self {
            podcasts,
            folders,
            root,
            open_folder: None,
            cursor: Cursor::default(),
            grid_sort: GridSort::default(),
            podcast_index,
            episode_screen: None,
            episodes: HashMap::new(),
            episode_sorts: HashMap::new(),
            pending_fetches: Vec::new(),
            new_releases: NewReleases::default(),
            archive: Archive::default(),
            up_next: UpNextState::Loading,
            up_next_screen: None,
            info: None,
            notes: HashMap::new(),
            pending_notes: Vec::new(),
            episode_art: EpisodeArt::new(true),
            help: None,
            up_next_changes: Vec::new(),
            up_next_refresh: true,
            up_next_last_request: 0,
            up_next_error: None,
            up_next_progress: HashMap::new(),
            now_playing: None,
            speed: Speed::NORMAL,
            player_requests: Vec::new(),
            progress_updates: Vec::new(),
            sync_error: None,
            badges: true,
            art_size,
            grid_cols: 1,
            visible_rows: 1,
            art_loaded: 0,
            art_total: 0,
            running: true,
        };
        app.sort_grid();
        app.art_total = app.artwork_jobs().len();
        app
    }

    /// The speed to start out with.
    pub fn with_speed(mut self, speed: Speed) -> Self {
        self.speed = speed;
        self
    }

    /// Whether to start out marking podcasts with a new episode.
    pub fn with_badges(mut self, badges: bool) -> Self {
        self.badges = badges;
        self
    }

    /// Artwork to load, with what's visible at the top level first.
    pub fn artwork_jobs(&self) -> Vec<Job> {
        let podcast_job = |i: usize| Job {
            target: Target::Podcast(i),
            uuids: vec![self.podcasts[i].podcast.uuid.clone()],
        };

        let mut jobs = Vec::new();
        for item in &self.root {
            match *item {
                Item::Podcast(i) => jobs.push(podcast_job(i)),
                Item::Folder(f) if !self.folders[f].items.is_empty() => jobs.push(Job {
                    target: Target::Folder(f),
                    uuids: self.folders[f]
                        .items
                        .iter()
                        .take(FOLDER_COVERS)
                        .filter_map(|item| match *item {
                            Item::Podcast(i) => Some(self.podcasts[i].podcast.uuid.clone()),
                            Item::Folder(_) => None,
                        })
                        .collect(),
                }),
                Item::Folder(_) => {}
            }
        }
        for folder in &self.folders {
            for item in &folder.items {
                if let Item::Podcast(i) = *item {
                    jobs.push(podcast_job(i));
                }
            }
        }
        jobs
    }

    pub async fn run(
        mut self,
        terminal: &mut DefaultTerminal,
        mut artwork: UnboundedReceiver<Loaded>,
        client: Arc<Client>,
        audio: BackendKind,
        picker: Arc<Picker>,
    ) -> anyhow::Result<()> {
        let mut events = EventStream::new();
        let (episodes_tx, mut episodes_rx) = mpsc::unbounded_channel();
        let (player_tx, mut player_rx) = mpsc::unbounded_channel();
        let (sync_tx, mut sync_rx) = mpsc::unbounded_channel();
        let (notes_tx, mut notes_rx) = mpsc::unbounded_channel();
        let (releases_tx, mut releases_rx) = mpsc::unbounded_channel();
        let (up_next_req_tx, up_next_req_rx) = mpsc::unbounded_channel();
        let (up_next_tx, mut up_next_rx) = mpsc::unbounded_channel();
        tokio::spawn(up_next_worker(client.clone(), up_next_req_rx, up_next_tx));
        let (archive_req_tx, archive_req_rx) = mpsc::unbounded_channel();
        let (archive_tx, mut archive_rx) = mpsc::unbounded_channel();
        let archiver = tokio::spawn(archive_worker(client.clone(), archive_req_rx, archive_tx));
        let (art_tx, mut art_rx) = mpsc::unbounded_channel();
        // What's being fetched for the episode on screen.
        let mut art_fetch: Option<(ArtFetch, JoinHandle<()>)> = None;
        // Started on first play, so a missing player (e.g. mpv not
        // installed) only matters if you play.
        let mut player: Option<Box<dyn AudioBackend>> = None;

        while self.running {
            // Carry out work queued by the last event before drawing.
            for request in std::mem::take(&mut self.player_requests) {
                match request {
                    PlayerRequest::Play { url, start_at } => {
                        if player.is_none() {
                            match player::start(audio, player_tx.clone()) {
                                Ok(p) => {
                                    p.set_speed(self.speed);
                                    player = Some(p);
                                }
                                Err(err) => {
                                    self.player_failed(format!("{err:#}"));
                                    continue;
                                }
                            }
                        }
                        if let Some(p) = &player {
                            p.play(&url, start_at);
                        }
                    }
                    PlayerRequest::TogglePause => {
                        if let Some(p) = &player {
                            p.toggle_pause();
                        }
                    }
                    PlayerRequest::Skip(secs) => {
                        if let Some(p) = &player {
                            p.skip(secs);
                        }
                    }
                    PlayerRequest::SetSpeed(speed) => {
                        if let Some(p) = &player {
                            p.set_speed(speed);
                        }
                    }
                }
            }

            for update in std::mem::take(&mut self.progress_updates) {
                let client = client.clone();
                let tx = sync_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(send_progress(&client, &update).await);
                });
            }

            for uuid in std::mem::take(&mut self.pending_fetches) {
                let client = client.clone();
                let tx = episodes_tx.clone();
                tokio::spawn(async move {
                    let result = client
                        .podcast_episodes(&uuid)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(EpisodesLoaded {
                        podcast_uuid: uuid,
                        result,
                    });
                });
            }

            for episode_uuid in std::mem::take(&mut self.pending_notes) {
                let client = client.clone();
                let tx = notes_tx.clone();
                tokio::spawn(async move {
                    let result = client.show_notes(&episode_uuid).await;
                    let _ = tx.send(NotesLoaded {
                        episode_uuid,
                        result: result.map_err(|e| e.to_string()),
                    });
                });
            }

            for update in std::mem::take(&mut self.archive.unsent) {
                self.archive.unconfirmed.push(update.clone());
                let _ = archive_req_tx.send(update);
            }

            if std::mem::take(&mut self.new_releases.requested) {
                let client = client.clone();
                let tx = releases_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(client.new_releases().await.map_err(|e| e.to_string()));
                });
            }

            if self.up_next_refresh || !self.up_next_changes.is_empty() {
                self.up_next_refresh = false;
                self.up_next_last_request += 1;
                let changes = std::mem::take(&mut self.up_next_changes);
                let _ = up_next_req_tx.send((self.up_next_last_request, changes));
            }

            terminal.draw(|f| self.render(f))?;

            // Drawing decides which episode's image is wanted. If that has
            // changed, the last one no longer matters.
            let missing = self.episode_art.missing();
            if missing.as_ref() != art_fetch.as_ref().map(|(fetch, _)| fetch) {
                if let Some((_, task)) = art_fetch.take() {
                    task.abort();
                }
                art_fetch = missing.map(|fetch| {
                    let (client, picker) = (client.clone(), picker.clone());
                    let (tx, size, wanted) = (art_tx.clone(), self.art_size, fetch.clone());
                    let task = tokio::spawn(async move {
                        let _ = tx.send(episode_art::fetch(&client, picker, size, wanted).await);
                    });
                    (fetch, task)
                });
            }

            tokio::select! {
                event = events.next() => match event {
                    Some(Ok(event)) => self.handle_event(event),
                    Some(Err(err)) => return Err(err.into()),
                    None => self.running = false,
                },
                Some(loaded) = episodes_rx.recv() => self.apply_episodes(loaded),
                Some(loaded) = notes_rx.recv() => self.apply_notes(loaded),
                Some(fetched) = art_rx.recv() => self.episode_art.apply(fetched),
                Some(result) = archive_rx.recv() => self.apply_archive_result(result),
                Some(result) = releases_rx.recv() => self.apply_new_releases(result),
                Some(result) = sync_rx.recv() => self.apply_sync_result(result),
                Some(synced) = up_next_rx.recv() => self.apply_up_next_synced(synced),
                Some(event) = player_rx.recv() => {
                    if matches!(event, PlayerEvent::Exited(_)) {
                        player = None;
                    }
                    self.apply_player_event(event);
                }
                Some(loaded) = artwork.recv() => {
                    self.apply_artwork(loaded);
                    // Batch whatever else is ready into a single redraw.
                    while let Ok(loaded) = artwork.try_recv() {
                        self.apply_artwork(loaded);
                    }
                }
            }
        }

        if let Some((_, task)) = art_fetch {
            task.abort();
        }

        // Save where playback stopped and any unsent edits, without
        // hanging on a slow network.
        self.save_progress();
        let updates = std::mem::take(&mut self.progress_updates);
        let changes = std::mem::take(&mut self.up_next_changes);
        let saves = futures::future::join_all(updates.iter().map(|u| send_progress(&client, u)));
        let up_next = async {
            for change in &changes {
                let _ = client.update_up_next(change).await;
            }
        };
        // Sending a change again does no harm, so include those on their way.
        archiver.abort();
        let archives = async {
            for update in self.archive.unconfirmed.iter().chain(&self.archive.unsent) {
                let _ = send_archive(&client, update).await;
            }
        };
        let all = futures::future::join3(saves, up_next, archives);
        let _ = tokio::time::timeout(QUIT_SYNC_TIMEOUT, all).await;
        Ok(())
    }

    fn apply_episodes(&mut self, loaded: EpisodesLoaded) {
        let state = match loaded.result {
            Ok(mut episodes) => {
                self.archive.update_fetched(episodes.iter_mut());
                self.update_latest(&loaded.podcast_uuid, &episodes);
                EpisodeLoad::Loaded(episodes)
            }
            Err(message) => EpisodeLoad::Failed(message),
        };
        self.episodes.insert(loaded.podcast_uuid.clone(), state);
        if let Some(screen) = &mut self.episode_screen
            && self.podcasts[screen.podcast].podcast.uuid == loaded.podcast_uuid
        {
            screen.selected = 0;
            screen.offset = 0;
            self.sort_episodes();
        }
        self.resolve_now_playing(&loaded.podcast_uuid);
    }

    /// Keep what's known about a podcast's latest episode up to date.
    fn update_latest<'a>(
        &mut self,
        podcast_uuid: &str,
        episodes: impl IntoIterator<Item = &'a Episode>,
    ) {
        if let Some(&i) = self.podcast_index.get(podcast_uuid) {
            for episode in episodes {
                self.podcasts[i].podcast.update_latest(episode);
            }
        }
    }

    /// The podcast, if `episode_uuid` is its latest episode.
    fn podcast_by_latest(
        &mut self,
        podcast_uuid: &str,
        episode_uuid: &str,
    ) -> Option<&mut Podcast> {
        let i = *self.podcast_index.get(podcast_uuid)?;
        let podcast = &mut self.podcasts[i].podcast;
        (podcast.last_episode_uuid.as_deref() == Some(episode_uuid)).then_some(podcast)
    }

    /// Whether a podcast, or any in a folder, has a new episode.
    fn has_new_episode(&self, item: Item) -> bool {
        match item {
            Item::Podcast(i) => self.podcasts[i].podcast.has_new_episode(),
            Item::Folder(f) => {
                let mut items = self.folders[f].items.iter();
                items.any(|&item| self.has_new_episode(item))
            }
        }
    }

    /// A subscribed podcast's episode list, if fetched.
    fn episodes_for(&self, podcast: usize) -> Option<&EpisodeLoad> {
        self.episodes.get(&self.podcasts[podcast].podcast.uuid)
    }

    /// Show a podcast's episodes, fetching them unless already loaded.
    fn open_episodes(&mut self, podcast: usize) {
        self.episode_screen = Some(EpisodeScreen {
            podcast,
            show_archived: false,
            order: Vec::new(),
            selected: 0,
            offset: 0,
            page: 1,
        });
        match self.episodes_for(podcast) {
            Some(EpisodeLoad::Loaded(_)) => self.sort_episodes(),
            Some(EpisodeLoad::Loading) => {}
            Some(EpisodeLoad::Failed(_)) | None => self.fetch_episodes(podcast),
        }
    }

    fn fetch_episodes(&mut self, podcast: usize) {
        let uuid = self.podcasts[podcast].podcast.uuid.clone();
        self.request_episodes(&uuid);
    }

    /// Fetch (or refetch) a podcast's episode list by uuid.
    fn request_episodes(&mut self, podcast_uuid: &str) {
        self.episodes
            .insert(podcast_uuid.to_string(), EpisodeLoad::Loading);
        self.pending_fetches.push(podcast_uuid.to_string());
    }

    fn apply_artwork(&mut self, loaded: Loaded) {
        let slot = match loaded.target {
            Target::Podcast(i) => self.podcasts.get_mut(i).map(|e| &mut e.art),
            Target::Folder(f) => self.folders.get_mut(f).map(|e| &mut e.art),
        };
        if let Some(art) = slot {
            *art = match loaded.result {
                Ok(cover) => Art::Ready(cover),
                Err(_) => Art::Failed,
            };
            self.art_loaded += 1;
        }
    }

    /// Tiles in the grid currently on screen.
    fn items(&self) -> &[Item] {
        match self.open_folder {
            Some((f, _)) => &self.folders[f].items,
            None => &self.root,
        }
    }

    fn selected_item(&self) -> Option<Item> {
        self.items().get(self.cursor.selected).copied()
    }

    fn enter(&mut self) {
        match self.selected_item() {
            Some(Item::Folder(f)) => {
                self.open_folder = Some((f, self.cursor));
                self.cursor = Cursor::default();
            }
            Some(Item::Podcast(i)) => self.open_episodes(i),
            None => {}
        }
    }

    fn leave(&mut self) {
        if self.help.take().is_some() || self.info.take().is_some() {
            return;
        }
        if self.up_next_screen.take().is_some() {
            return;
        }
        if self.new_releases.screen.take().is_some() || self.episode_screen.take().is_some() {
            return;
        }
        if let Some((_, root_cursor)) = self.open_folder.take() {
            self.cursor = root_cursor;
        }
    }

    fn handle_event(&mut self, event: Event) {
        if let Event::Key(key) = event
            && key.kind == KeyEventKind::Press
        {
            self.handle_key(key);
        }
        // Resize events need no handling: the next draw relays out the grid.
    }

    /// Whether the view is the cover grid, of everything or of a folder.
    fn on_grid(&self) -> bool {
        self.up_next_screen.is_none()
            && self.new_releases.screen.is_none()
            && self.episode_screen.is_none()
    }

    fn handle_key(&mut self, key: KeyEvent) {
        // On the cover grid the plain arrows move the selection.
        let skips = !self.on_grid() || key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Left if skips => self.skip(playback::SKIP_BACK_SECS),
            KeyCode::Right if skips => self.skip(playback::SKIP_AHEAD_SECS),
            KeyCode::Char('q') => self.running = false,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.running = false
            }
            KeyCode::Esc | KeyCode::Backspace => self.leave(),
            KeyCode::Char(' ') => self.toggle_pause(),
            KeyCode::Char(']') => self.set_speed(self.speed.faster()),
            KeyCode::Char('[') => self.set_speed(self.speed.slower()),
            KeyCode::Char('\\') => self.set_speed(Speed::NORMAL),
            KeyCode::Char('?') => self.toggle_help(),
            KeyCode::Char('u') => {
                (self.help, self.info) = (None, None);
                self.toggle_up_next_screen();
            }
            KeyCode::Char('N') => {
                (self.help, self.info) = (None, None);
                self.toggle_new_releases_screen();
            }
            _ if self.help.is_some() => self.handle_help_key(key),
            _ if self.info.is_some() => self.handle_info_key(key),
            _ if self.up_next_screen.is_some() => self.handle_up_next_key(key),
            _ if self.new_releases.screen.is_some() => self.handle_new_releases_key(key),
            _ if self.episode_screen.is_some() => self.handle_episode_key(key),
            _ => self.handle_grid_key(key),
        }
    }

    fn handle_grid_key(&mut self, key: KeyEvent) {
        let cols = self.grid_cols.max(1);
        let page = cols * self.visible_rows.max(1);
        let last = self.items().len().saturating_sub(1);
        let sel = &mut self.cursor.selected;

        match key.code {
            KeyCode::Enter => self.enter(),
            KeyCode::Char(key @ ('s' | 'S')) => self.change_grid_sort(key == 'S'),
            KeyCode::Char('*') => self.badges = !self.badges,
            KeyCode::Left | KeyCode::Char('h') => *sel = sel.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => *sel = (*sel + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => *sel = sel.saturating_sub(cols),
            KeyCode::Down | KeyCode::Char('j') => {
                if *sel + cols <= last {
                    *sel += cols;
                }
            }
            KeyCode::PageUp => *sel = sel.saturating_sub(page),
            KeyCode::PageDown => *sel = (*sel + page).min(last),
            KeyCode::Home | KeyCode::Char('g') => *sel = 0,
            KeyCode::End | KeyCode::Char('G') => *sel = last,
            _ => {}
        }
    }

    fn render(&mut self, f: &mut Frame) {
        let now_playing_h = u16::from(self.now_playing.is_some());
        let [header, body, now_playing, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(now_playing_h),
            Constraint::Length(1),
        ])
        .areas(f.area());

        self.episode_art.clear();
        self.render_header(f, header);
        self.render_now_playing(f, now_playing);
        if self.help.is_some() {
            self.render_help(f, body);
            self.render_help_footer(f, footer);
        } else if self.info.is_some() {
            self.render_info(f, body);
            self.render_info_footer(f, footer);
        } else if self.up_next_screen.is_some() {
            self.render_up_next(f, body);
            self.render_up_next_footer(f, footer);
        } else if self.new_releases.screen.is_some() {
            self.render_new_releases(f, body);
            self.render_new_releases_footer(f, footer);
        } else if self.episode_screen.is_some() {
            self.render_episodes(f, body);
            self.render_episodes_footer(f, footer);
        } else {
            self.render_grid(f, body);
            self.render_footer(f, footer);
        }
    }

    fn render_header(&self, f: &mut Frame, area: Rect) {
        let mut spans = vec![" Pocket Casts ".bold().reversed()];
        if let Some((idx, _)) = self.open_folder
            && self.up_next_screen.is_none()
            && self.new_releases.screen.is_none()
        {
            let name = &self.folders[idx].folder.name;
            spans.push(format!(" › {name} ").fg(FOLDER_COLOR).bold());
        }
        match (&self.episode_screen, self.open_folder) {
            _ if self.up_next_screen.is_some() => {
                spans.push(" › Up Next ".bold());
            }
            _ if self.new_releases.screen.is_some() => {
                spans.push(" › New Releases ".bold());
            }
            (Some(screen), _) => {
                let title = &self.podcasts[screen.podcast].podcast.title;
                spans.push(format!(" › {title} ").bold());
            }
            (None, Some((idx, _))) => {
                let n = self.folders[idx].items.len();
                spans.push(Span::raw(format!(" {n} podcasts")));
            }
            (None, None) => spans.push(Span::raw(format!(
                "  {} subscriptions",
                self.podcasts.len()
            ))),
        }
        if self.on_grid()
            && let Some(order) = self.grid_sort.label()
        {
            spans.push(format!(" · {order}").into());
        }
        if self.art_loaded < self.art_total {
            spans.push(format!("  · artwork {}/{}", self.art_loaded, self.art_total).dark_gray());
        }
        f.render_widget(Line::from(spans), area);
    }

    fn render_grid(&mut self, f: &mut Frame, area: Rect) {
        if self.items().is_empty() {
            let msg = if self.open_folder.is_some() {
                "This folder is empty. Press Esc to go back."
            } else {
                "No subscribed podcasts."
            };
            f.render_widget(Paragraph::new(msg).centered(), area);
            return;
        }

        // Tile = border + art + one title line.
        let tile_w = self.art_size.width + 2;
        let tile_h = self.art_size.height + 3;

        let cols = usize::from(((area.width + GAP) / (tile_w + GAP)).max(1));
        let rows = usize::from((area.height / tile_h).max(1));
        self.grid_cols = cols;
        self.visible_rows = rows;

        // Keep the selection on screen.
        let cursor = &mut self.cursor;
        let sel_row = cursor.selected / cols;
        if sel_row < cursor.scroll_row {
            cursor.scroll_row = sel_row;
        } else if sel_row >= cursor.scroll_row + rows {
            cursor.scroll_row = sel_row + 1 - rows;
        }

        let used_w = cols as u16 * tile_w + (cols as u16 - 1) * GAP;
        let left = area.x + area.width.saturating_sub(used_w) / 2;

        let items = self.items();
        let first = self.cursor.scroll_row * cols;
        let last = (first + rows * cols).min(items.len());

        for (pos, &item) in items[first..last].iter().enumerate() {
            let (r, c) = ((pos / cols) as u16, (pos % cols) as u16);
            let tile = Rect::new(
                left + c * (tile_w + GAP),
                area.y + r * tile_h,
                tile_w,
                tile_h,
            )
            .intersection(area);
            if tile.width < tile_w || tile.height < tile_h {
                continue; // don't draw partially visible tiles
            }
            self.render_tile(f, tile, item, first + pos == self.cursor.selected);
        }
    }

    fn render_tile(&self, f: &mut Frame, tile: Rect, item: Item, selected: bool) {
        let (art, title, is_folder) = match item {
            Item::Podcast(i) => {
                let e = &self.podcasts[i];
                (&e.art, e.podcast.title.clone(), false)
            }
            Item::Folder(idx) => {
                let e = &self.folders[idx];
                (&e.art, format!("▸ {}", e.folder.name), true)
            }
        };

        let is_new = self.badges && self.has_new_episode(item);
        // The title gets the badge while there's no cover for it.
        let title = match art {
            Art::Loading | Art::Failed if is_new => format!("● {title}"),
            _ => title,
        };

        let accent = if selected {
            Color::Yellow
        } else if is_folder {
            FOLDER_COLOR
        } else {
            Color::DarkGray
        };
        let block = Block::bordered()
            .border_type(if selected {
                BorderType::Thick
            } else {
                BorderType::Rounded
            })
            .border_style(Style::new().fg(accent).add_modifier(if selected {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }));
        let inner = block.inner(tile);
        f.render_widget(block, tile);

        let [art_area, title_area] = Layout::vertical([
            Constraint::Length(self.art_size.height),
            Constraint::Length(1),
        ])
        .areas(inner);

        match art {
            Art::Ready(cover) => {
                let proto = if is_new { &cover.badged } else { &cover.plain };
                render_art(f, art_area, proto);
            }
            Art::Loading => render_placeholder(f, art_area, "loading…"),
            Art::Failed if is_folder => render_placeholder(f, art_area, "empty folder"),
            Art::Failed => render_placeholder(f, art_area, "no artwork"),
        }

        let title = truncate(&title, usize::from(title_area.width));
        let title_style = match (selected, is_folder) {
            (true, _) => Style::new().fg(Color::Yellow).bold(),
            (false, true) => Style::new().fg(FOLDER_COLOR).bold(),
            (false, false) => Style::new(),
        };
        f.render_widget(Line::styled(title, title_style).centered(), title_area);
    }

    fn render_footer(&self, f: &mut Frame, area: Rect) {
        let (pause, skip) = match self.now_playing {
            Some(_) => (" · Space play/pause", " · Shift+←→ skip · [ ] speed"),
            None => ("", ""),
        };
        let back = match self.open_folder {
            Some(_) => " · Esc back",
            None => "",
        };
        let full = format!(
            " ←↓↑→/hjkl move · Enter open{pause}{skip} · s sort · N new releases · u up next{back} · q quit "
        );
        let medium =
            format!(" Enter open{pause} · s sort · N new releases · u up next{back} · q quit ");
        let short = format!(" Enter open · N new releases · u up next{back} · q quit ");
        let (help, help_w) = fitting_help(
            area,
            &[&full, &medium, &short, " N new releases · u up next "],
        );
        let [info_area, help_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(help_w)]).areas(area);

        let info = match self.selected_item() {
            Some(Item::Podcast(i)) => {
                let p = &self.podcasts[i].podcast;
                let mut spans = vec![Span::raw(" "), p.title.as_str().bold()];
                if !p.author.is_empty() {
                    spans.push(Span::raw(format!(" — {}", p.author)));
                }
                Line::from(spans)
            }
            Some(Item::Folder(idx)) => {
                let e = &self.folders[idx];
                let n = e.items.len();
                Line::from(vec![
                    Span::raw(" "),
                    format!("▸ {}", e.folder.name).fg(FOLDER_COLOR).bold(),
                    Span::raw(format!(" — {n} podcast{}", if n == 1 { "" } else { "s" })),
                ])
            }
            None => Line::default(),
        };
        f.render_widget(info, info_area);
        f.render_widget(Line::from(help).dark_gray().right_aligned(), help_area);
    }
}

fn render_placeholder(f: &mut Frame, area: Rect, text: &str) {
    let [mid] = Layout::vertical([Constraint::Length(1)])
        .flex(Flex::Center)
        .areas(area);
    f.render_widget(Line::from(text).dark_gray().centered(), mid);
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::episode_art::ArtFetched;
    use super::*;
    use crossterm::event::KeyEvent;
    use pcast_tui::pocketcasts::NewRelease;
    use pcast_tui::pocketcasts::{PlayingStatus, UpNextEpisode, UpNextList};
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;

    fn podcast(i: usize, folder: &str, pos: i32) -> Podcast {
        serde_json::from_value(json!({
            "uuid": format!("uuid-{i}"),
            "title": format!("Podcast {i} with a long title"),
            "author": "Someone",
            "folderUuid": folder,
            "sortPosition": pos,
        }))
        .unwrap()
    }

    fn folder(uuid: &str, name: &str, pos: i32) -> Folder {
        serde_json::from_value(json!({
            "folderUuid": uuid,
            "name": name,
            "sortPosition": pos,
        }))
        .unwrap()
    }

    fn size() -> Size {
        let font = Picker::halfblocks().font_size();
        art_size(font.width, font.height)
    }

    fn fake_art(seed: usize) -> Art {
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(280, 280, |x, y| {
            image::Rgb([x as u8, y as u8, (seed * 40) as u8])
        }));
        Art::Ready(crate::artwork::encode(&Picker::halfblocks(), img, size()).unwrap())
    }

    /// Root: podcast 0, folder "News" (podcasts 2, 1), podcast 3,
    /// folder "Empty", plus podcast 4 whose folder doesn't exist.
    fn library() -> App {
        let podcasts = vec![
            podcast(0, "", 0),
            podcast(1, "news", 1),
            podcast(2, "news", 0),
            podcast(3, "", 2),
            podcast(4, "missing", 4),
        ];
        let folders = vec![folder("news", "News", 1), folder("empty", "Empty", 3)];
        App::new(podcasts, folders, size())
    }

    fn flat(n: usize) -> App {
        let podcasts = (0..n).map(|i| podcast(i, "", i as i32)).collect();
        let mut app = App::new(podcasts, vec![], size());
        for (i, e) in app.podcasts.iter_mut().enumerate() {
            e.art = match i % 3 {
                0 => fake_art(i),
                1 => Art::Loading,
                _ => Art::Failed,
            };
        }
        app
    }

    fn draw(app: &mut App, w: u16, h: u16) -> Terminal<TestBackend> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.render(f)).unwrap();
        if std::env::var("SHOW").is_ok() {
            println!("{}", t.backend());
        }
        t
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::from(code));
    }

    #[test]
    fn grid_layout_and_navigation() {
        let mut app = flat(10);
        draw(&mut app, 100, 40);
        // 100 cols / (22 + 1) = 4 tiles per row.
        assert_eq!(app.grid_cols, 4);

        press(&mut app, KeyCode::Down);
        assert_eq!(app.cursor.selected, 4);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.cursor.selected, 5);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.cursor.selected, 9);
        press(&mut app, KeyCode::Down); // no row below
        assert_eq!(app.cursor.selected, 9);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.cursor.selected, 0);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.cursor.selected, 9);

        // Selection at the end scrolls the grid.
        draw(&mut app, 100, 20);
        assert!(app.cursor.scroll_row > 0);
        let row = app.cursor.selected / app.grid_cols;
        assert!(row < app.cursor.scroll_row + app.visible_rows);
    }

    #[test]
    fn root_groups_podcasts_into_folders() {
        let app = library();
        assert_eq!(
            app.root,
            vec![
                Item::Podcast(0),
                Item::Folder(0),
                Item::Podcast(3),
                Item::Folder(1),
                Item::Podcast(4),
            ]
        );
        assert_eq!(
            app.folders[0].items,
            vec![Item::Podcast(2), Item::Podcast(1)]
        );
        assert!(app.folders[1].items.is_empty());

        // Root covers and the News collage load before covers inside folders;
        // the empty folder gets no job.
        let targets: Vec<Target> = app.artwork_jobs().iter().map(|j| j.target).collect();
        assert_eq!(
            targets,
            vec![
                Target::Podcast(0),
                Target::Folder(0),
                Target::Podcast(3),
                Target::Podcast(4),
                Target::Podcast(2),
                Target::Podcast(1),
            ]
        );
        assert_eq!(app.artwork_jobs()[1].uuids, vec!["uuid-2", "uuid-1"]);
    }

    #[test]
    fn enter_and_leave_folder() {
        let mut app = library();
        let t = draw(&mut app, 120, 40);
        assert!(format!("{}", t.backend()).contains("▸ News"));

        // Enter on a podcast opens its episodes; Esc comes back.
        press(&mut app, KeyCode::Enter);
        assert!(app.open_folder.is_none());
        assert_eq!(app.episode_screen.as_ref().map(|s| s.podcast), Some(0));
        press(&mut app, KeyCode::Esc);
        assert!(app.episode_screen.is_none());

        press(&mut app, KeyCode::Right);
        assert_eq!(app.selected_item(), Some(Item::Folder(0)));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.open_folder.map(|(f, _)| f), Some(0));
        assert_eq!(app.items(), &[Item::Podcast(2), Item::Podcast(1)]);
        assert_eq!(app.cursor.selected, 0);

        let t = draw(&mut app, 120, 40);
        let screen = format!("{}", t.backend());
        assert!(screen.contains("› News"));
        assert!(screen.contains("Podcast 2"));
        assert!(!screen.contains("Podcast 0"));

        // Movement is bounded by the folder's contents.
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.cursor.selected, 1);

        // Esc returns to the root with the folder still selected.
        press(&mut app, KeyCode::Esc);
        assert!(app.open_folder.is_none());
        assert_eq!(app.selected_item(), Some(Item::Folder(0)));

        // Esc at the root doesn't quit.
        press(&mut app, KeyCode::Esc);
        assert!(app.running);
    }

    #[test]
    fn empty_folder_and_empty_library() {
        let mut app = library();
        app.cursor.selected = 3; // "Empty" folder
        press(&mut app, KeyCode::Enter);
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("This folder is empty"));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.cursor.selected, 0);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.cursor.selected, 3);

        let mut app = flat(0);
        draw(&mut app, 80, 20);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.cursor.selected, 0);
        assert!(app.open_folder.is_none());
    }

    #[test]
    fn artwork_results_fill_slots() {
        let mut app = library();
        app.apply_artwork(Loaded {
            target: Target::Folder(0),
            result: Err(anyhow::anyhow!("nope")),
        });
        assert!(matches!(app.folders[0].art, Art::Failed));
        assert_eq!(app.art_loaded, 1);
        // Out-of-range targets are ignored.
        app.apply_artwork(Loaded {
            target: Target::Podcast(99),
            result: Err(anyhow::anyhow!("nope")),
        });
        assert_eq!(app.art_loaded, 1);
    }

    fn episode(uuid: &str, published: &str, archived: bool, status: PlayingStatus) -> Episode {
        Episode {
            uuid: uuid.into(),
            title: format!("Episode {uuid}"),
            published: Some(published.into()),
            duration: Some(3600),
            url: (uuid != "nourl").then(|| format!("https://example.com/{uuid}.mp3")),
            file_type: None,
            file_size: None,
            episode_type: None,
            archived,
            starred: uuid == "e2",
            status,
            played_up_to: if status == PlayingStatus::InProgress {
                1200
            } else {
                0
            },
        }
    }

    fn loaded(podcast: usize) -> EpisodesLoaded {
        EpisodesLoaded {
            podcast_uuid: format!("uuid-{podcast}"),
            result: Ok(vec![
                episode(
                    "e1",
                    "2026-12-10T00:00:00Z",
                    false,
                    PlayingStatus::NotPlayed,
                ),
                episode("e2", "2026-12-03T00:00:00Z", true, PlayingStatus::Played),
                episode(
                    "e3",
                    "2026-11-26T00:00:00Z",
                    false,
                    PlayingStatus::InProgress,
                ),
                episode("e4", "2026-11-19T00:00:00Z", true, PlayingStatus::Played),
            ]),
        }
    }

    fn visible_uuids(app: &App) -> Vec<String> {
        app.visible_episodes()
            .iter()
            .map(|e| e.uuid.clone())
            .collect()
    }

    #[test]
    fn episode_screen_fetches_once_and_filters_archived() {
        let mut app = library();
        press(&mut app, KeyCode::Enter); // podcast 0
        assert_eq!(std::mem::take(&mut app.pending_fetches), ["uuid-0"]);
        assert!(matches!(app.episodes_for(0), Some(EpisodeLoad::Loading)));
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("Loading episodes"));

        app.apply_episodes(loaded(0));
        assert_eq!(visible_uuids(&app), ["e1", "e3"]);
        let t = draw(&mut app, 120, 30);
        let screen = format!("{}", t.backend());
        assert!(screen.contains("unarchived episodes"));
        assert!(screen.contains("Episode e1"));
        assert!(screen.contains("40m left"));
        assert!(!screen.contains("Episode e2"));
        assert!(screen.contains("› Podcast 0"));

        // Select e3, then show archived: selection stays on e3.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('A'));
        assert_eq!(visible_uuids(&app), ["e1", "e2", "e3", "e4"]);
        assert_eq!(app.selected_episode().map(|e| e.uuid.as_str()), Some("e3"));
        let t = draw(&mut app, 120, 30);
        let screen = format!("{}", t.backend());
        assert!(screen.contains("all episodes"));
        assert!(screen.contains("Episode e2 · archived"));

        // Select archived e4, then hide archived: selection clamps to e3.
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.selected_episode().map(|e| e.uuid.as_str()), Some("e4"));
        press(&mut app, KeyCode::Char('A'));
        assert_eq!(app.selected_episode().map(|e| e.uuid.as_str()), Some("e3"));

        // Leaving and re-entering reuses the loaded list, unfiltered again.
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Enter);
        assert!(app.pending_fetches.is_empty());
        assert_eq!(visible_uuids(&app), ["e1", "e3"]);

        // r refetches.
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.pending_fetches, ["uuid-0"]);
    }

    #[test]
    fn episode_screen_errors_and_stale_results() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(EpisodesLoaded {
            podcast_uuid: "uuid-0".into(),
            result: Err("boom".into()),
        });
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("Couldn't load episodes: boom"));

        // A result for another podcast doesn't disturb this screen.
        app.cursor.selected = 0;
        app.episode_screen.as_mut().unwrap().selected = 0;
        app.apply_episodes(loaded(3));
        assert!(matches!(app.episodes_for(0), Some(EpisodeLoad::Failed(_))));
        assert!(app.visible_episodes().is_empty());

        // Only archived episodes: explain how to see them.
        app.apply_episodes(EpisodesLoaded {
            podcast_uuid: "uuid-0".into(),
            result: Ok(vec![episode(
                "x",
                "2026-01-01T00:00:00Z",
                true,
                PlayingStatus::Played,
            )]),
        });
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("Press A to show archived"));

        // Narrow terminals drop the details panel but still list episodes.
        press(&mut app, KeyCode::Char('A'));
        let t = draw(&mut app, 50, 20);
        assert!(format!("{}", t.backend()).contains("Episode x"));
    }

    fn requests(app: &mut App) -> Vec<PlayerRequest> {
        std::mem::take(&mut app.player_requests)
    }

    fn play_state(app: &App) -> Option<playback::PlayState> {
        app.now_playing.as_ref().map(|np| np.state.clone())
    }

    #[test]
    fn enter_plays_episode_and_space_toggles_pause() {
        let mut app = library();
        // Space with nothing playing does nothing.
        press(&mut app, KeyCode::Char(' '));
        assert!(requests(&mut app).is_empty());

        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));

        // e1 is unplayed: starts from the beginning.
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            requests(&mut app),
            [PlayerRequest::Play {
                url: "https://example.com/e1.mp3".into(),
                start_at: 0
            }]
        );
        assert_eq!(play_state(&app), Some(playback::PlayState::Loading));
        assert_eq!(app.playing_uuid(), Some("e1"));

        // Events from the previous file are ignored until the new one loads.
        app.apply_player_event(PlayerEvent::Position(999));
        assert_eq!(app.now_playing.as_ref().unwrap().position, 0);
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Duration(3500));
        app.apply_player_event(PlayerEvent::Position(65));
        let np = app.now_playing.as_ref().unwrap();
        assert_eq!((np.position, np.duration), (65, Some(3500)));

        // Space works from the episode screen and from the grid.
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);
        app.apply_player_event(PlayerEvent::Paused(true));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);

        // The now-playing bar shows on the grid too.
        let t = draw(&mut app, 120, 30);
        let screen = format!("{}", t.backend());
        assert!(screen.contains("⏸ Episode e1 — Podcast 0"));
        assert!(screen.contains("paused"));
        assert!(screen.contains("1:05 / 58:20"));
        assert!(screen.contains("Space play/pause"));
    }

    #[test]
    fn resume_switch_and_finish() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));

        // e3 is in progress at 1200s: resumes there.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            requests(&mut app),
            [PlayerRequest::Play {
                url: "https://example.com/e3.mp3".into(),
                start_at: 1200
            }]
        );
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Position(1500));

        // The table marks the playing episode.
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("♪"));

        // Enter on the same episode while paused resumes rather than restarts.
        app.apply_player_event(PlayerEvent::Paused(true));
        press(&mut app, KeyCode::Enter);
        assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);
        app.apply_player_event(PlayerEvent::Paused(false));
        press(&mut app, KeyCode::Enter);
        assert!(requests(&mut app).is_empty());

        // Switching episodes records local progress on the old one.
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Enter);
        assert_eq!(requests(&mut app).len(), 1);
        let Some(EpisodeLoad::Loaded(eps)) = app.episodes_for(0) else {
            panic!("episodes not loaded");
        };
        let e3 = eps.iter().find(|e| e.uuid == "e3").unwrap();
        assert_eq!(e3.played_up_to, 1500);

        // Finishing marks it played, takes it off Up Next, and starts the
        // next episode there (e3, which "play now" pushed down) where it was.
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Finished);
        let Some(EpisodeLoad::Loaded(eps)) = app.episodes_for(0) else {
            panic!("episodes not loaded");
        };
        assert_eq!(eps[0].status, PlayingStatus::Played);
        assert_eq!(app.playing_uuid(), Some("e3"));
        assert_eq!(
            requests(&mut app),
            [PlayerRequest::Play {
                url: "https://example.com/e3.mp3".into(),
                start_at: 1500
            }]
        );
        let queue: Vec<&str> = app.up_next_list().iter().map(|e| e.uuid.as_str()).collect();
        assert_eq!(queue, ["e3"]);

        // When the last one finishes, playback stops.
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Finished);
        assert_eq!(play_state(&app), Some(playback::PlayState::Finished));
        assert_eq!(app.playing_uuid(), None);
        assert!(app.up_next_list().is_empty());
        // Space after finishing does nothing.
        press(&mut app, KeyCode::Char(' '));
        assert!(requests(&mut app).is_empty());
    }

    #[test]
    fn playback_failures_are_shown() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(EpisodesLoaded {
            podcast_uuid: "uuid-0".into(),
            result: Ok(vec![
                episode(
                    "nourl",
                    "2026-12-10T00:00:00Z",
                    false,
                    PlayingStatus::NotPlayed,
                ),
                episode(
                    "e1",
                    "2026-12-09T00:00:00Z",
                    false,
                    PlayingStatus::NotPlayed,
                ),
            ]),
        });

        press(&mut app, KeyCode::Enter);
        assert!(requests(&mut app).is_empty());
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("✗ Episode nourl"));
        assert!(format!("{}", t.backend()).contains("episode has no audio URL"));

        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(requests(&mut app).len(), 1);
        app.player_failed("couldn't start mpv; is it installed and on PATH?".into());
        let t = draw(&mut app, 140, 30);
        assert!(format!("{}", t.backend()).contains("couldn't start mpv"));

        // The player dying mid-play is reported too.
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Down);
        app.now_playing = None;
        press(&mut app, KeyCode::Enter);
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Exited("mpv exited".into()));
        assert_eq!(
            play_state(&app),
            Some(playback::PlayState::Failed(
                "player stopped: mpv exited".into()
            ))
        );
    }

    fn saved(app: &mut App) -> Vec<(String, u64, u64, PlayingStatus)> {
        std::mem::take(&mut app.progress_updates)
            .into_iter()
            .map(|u| {
                assert_eq!(u.podcast_uuid, "uuid-0");
                (u.episode_uuid, u.position, u.duration, u.status)
            })
            .collect()
    }

    #[test]
    fn progress_is_saved_periodically_and_on_pause() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));

        // e3 resumes at 1200s. Nothing is saved while loading.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        app.apply_player_event(PlayerEvent::Paused(true));
        assert!(saved(&mut app).is_empty());
        app.apply_player_event(PlayerEvent::Paused(false));
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Duration(3500));

        // Every 30s of playback.
        app.apply_player_event(PlayerEvent::Position(1201));
        app.apply_player_event(PlayerEvent::Position(1229));
        assert!(saved(&mut app).is_empty());
        app.apply_player_event(PlayerEvent::Position(1230));
        assert_eq!(
            saved(&mut app),
            [("e3".into(), 1230, 3500, PlayingStatus::InProgress)]
        );
        app.apply_player_event(PlayerEvent::Position(1259));
        assert!(saved(&mut app).is_empty());
        app.apply_player_event(PlayerEvent::Position(1260));
        assert_eq!(saved(&mut app).len(), 1);

        // On pause, but not on unpause.
        app.apply_player_event(PlayerEvent::Position(1271));
        app.apply_player_event(PlayerEvent::Paused(true));
        assert_eq!(
            saved(&mut app),
            [("e3".into(), 1271, 3500, PlayingStatus::InProgress)]
        );
        app.apply_player_event(PlayerEvent::Paused(false));
        assert!(saved(&mut app).is_empty());

        // On switching episodes: the old one is saved; the new one isn't yet.
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            saved(&mut app),
            [("e3".into(), 1271, 3500, PlayingStatus::InProgress)]
        );
    }

    #[test]
    fn progress_is_saved_on_finish_and_crash() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));

        // Finishing marks the episode played at its full length.
        press(&mut app, KeyCode::Enter); // e1
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Duration(3000));
        app.apply_player_event(PlayerEvent::Position(2999));
        saved(&mut app); // the jump from 0 triggers a periodic save
        app.apply_player_event(PlayerEvent::Finished);
        assert_eq!(
            saved(&mut app),
            [("e1".into(), 3000, 3000, PlayingStatus::Played)]
        );
        // It's only saved as played once (e.g. not again on quit).
        app.save_progress();
        assert!(saved(&mut app).is_empty());

        // The player dying mid-episode saves where it got to.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter); // e3
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Position(1210));
        app.apply_player_event(PlayerEvent::Exited("mpv exited".into()));
        assert_eq!(
            saved(&mut app),
            [("e3".into(), 1210, 3600, PlayingStatus::InProgress)]
        );
        // Nothing playing: quitting saves nothing more.
        app.save_progress();
        assert!(saved(&mut app).is_empty());
    }

    #[test]
    fn failed_saves_are_shown_until_one_succeeds() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));
        press(&mut app, KeyCode::Enter);
        app.apply_player_event(PlayerEvent::FileLoaded);

        app.apply_sync_result(Err("HTTP request failed".into()));
        let t = draw(&mut app, 160, 30);
        assert!(format!("{}", t.backend()).contains("⚠ progress not saved: HTTP request failed"));

        app.apply_sync_result(Ok(()));
        let t = draw(&mut app, 160, 30);
        assert!(!format!("{}", t.backend()).contains("progress not saved"));
    }

    fn queued(uuid: &str, podcast: &str) -> UpNextEpisode {
        UpNextEpisode {
            uuid: uuid.into(),
            title: Some(format!("Queued {uuid}")),
            url: Some(format!("https://example.com/{uuid}.mp3")),
            podcast: Some(podcast.into()),
            published: Some("2026-12-01T00:00:00Z".into()),
        }
    }

    /// Simulate the run loop sending a sync and the server answering it.
    fn server_queue(app: &mut App, episodes: Vec<UpNextEpisode>) {
        app.up_next_refresh = false;
        app.up_next_last_request += 1;
        app.up_next_changes.clear();
        let id = app.up_next_last_request;
        app.apply_up_next_synced(UpNextSynced {
            id,
            list: Some(UpNextList {
                episodes,
                ..Default::default()
            }),
            error: None,
        });
    }

    fn queue_uuids(app: &App) -> Vec<String> {
        app.up_next_list().iter().map(|e| e.uuid.clone()).collect()
    }

    fn shift(app: &mut App, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::SHIFT));
    }

    #[test]
    fn startup_shows_top_of_up_next_ready_to_play() {
        let mut app = library();
        assert!(app.up_next_refresh, "loads Up Next on startup");

        server_queue(
            &mut app,
            vec![queued("e3", "uuid-0"), queued("x", "uuid-3")],
        );
        // The top episode's saved position comes from its podcast's list.
        assert_eq!(play_state(&app), Some(playback::PlayState::Preparing));
        assert_eq!(std::mem::take(&mut app.pending_fetches), ["uuid-0"]);
        app.apply_episodes(loaded(0));

        assert_eq!(play_state(&app), Some(playback::PlayState::Ready));
        assert!(requests(&mut app).is_empty(), "doesn't play by itself");
        let t = draw(&mut app, 140, 30);
        let screen = format!("{}", t.backend());
        assert!(screen.contains("Queued e3 — Podcast 0"));
        assert!(screen.contains("Space to play"));
        assert!(screen.contains("20:00 / 1:00:00"));

        // Space starts it at the saved position.
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(
            requests(&mut app),
            [PlayerRequest::Play {
                url: "https://example.com/e3.mp3".into(),
                start_at: 1200
            }]
        );
        // Later syncs don't replace what's playing.
        server_queue(&mut app, vec![queued("x", "uuid-3")]);
        assert_eq!(app.playing_uuid(), Some("e3"));
    }

    #[test]
    fn up_next_screen_reorders_queue() {
        let mut app = library();
        server_queue(
            &mut app,
            vec![
                queued("now", "uuid-0"),
                queued("a", "uuid-1"),
                queued("b", "uuid-2"),
                queued("c", "uuid-3"),
            ],
        );
        app.pending_fetches.clear();
        app.up_next_changes.clear();

        press(&mut app, KeyCode::Char('u'));
        let t = draw(&mut app, 140, 30);
        let screen = format!("{}", t.backend());
        assert!(screen.contains("› Up Next"));
        assert!(screen.contains("3 queued"));
        assert!(screen.contains("Queued a"));
        assert!(screen.contains("Podcast 1"));
        assert!(screen.contains("Shift+↑↓/K J reorder"));

        // The current episode can't be moved.
        shift(&mut app, KeyCode::Down);
        assert_eq!(queue_uuids(&app), ["now", "a", "b", "c"]);
        assert!(app.up_next_changes.is_empty());

        // Shift+Down moves "a" below "b" and syncs the whole order.
        press(&mut app, KeyCode::Down);
        shift(&mut app, KeyCode::Down);
        assert_eq!(queue_uuids(&app), ["now", "b", "a", "c"]);
        assert_eq!(app.up_next_screen.as_ref().unwrap().selected, 2);
        // The whole new order is sent, current episode first.
        match app.up_next_changes.as_slice() {
            [UpNextChange::Replace(episodes)] => {
                let order: Vec<&str> = episodes.iter().map(|e| e.uuid.as_str()).collect();
                assert_eq!(order, ["now", "b", "a", "c"]);
            }
            other => panic!("expected one replace, got {other:?}"),
        }

        // K/J work too; nothing moves above the current episode or off the end.
        press(&mut app, KeyCode::Char('K'));
        press(&mut app, KeyCode::Char('K'));
        assert_eq!(queue_uuids(&app), ["now", "a", "b", "c"]);
        press(&mut app, KeyCode::Char('G'));
        shift(&mut app, KeyCode::Down);
        assert_eq!(queue_uuids(&app), ["now", "a", "b", "c"]);
        assert_eq!(app.up_next_changes.len(), 2);

        // A reply to an older sync doesn't undo the newer edit.
        app.up_next_last_request = 5;
        app.apply_up_next_synced(UpNextSynced {
            id: 4,
            list: Some(UpNextList {
                episodes: vec![queued("now", "uuid-0"), queued("b", "uuid-2")],
                ..Default::default()
            }),
            error: None,
        });
        assert_eq!(queue_uuids(&app), ["now", "a", "b", "c"]);

        // u and Esc both close the screen.
        press(&mut app, KeyCode::Char('u'));
        assert!(app.up_next_screen.is_none());
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Esc);
        assert!(app.up_next_screen.is_none());
    }

    #[test]
    fn enter_in_up_next_plays_that_episode_now() {
        let mut app = library();
        app.apply_episodes(loaded(0));
        server_queue(
            &mut app,
            vec![queued("e1", "uuid-0"), queued("other", "unsubscribed")],
        );
        app.up_next_changes.clear();

        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);

        // It moves to the top, as "play now", and plays once prepared.
        assert_eq!(queue_uuids(&app), ["other", "e1"]);
        assert!(matches!(
            app.up_next_changes.as_slice(),
            [UpNextChange::PlayNow(episode)] if episode.uuid == "other"
        ));
        assert_eq!(app.up_next_screen.as_ref().unwrap().selected, 0);
        assert_eq!(std::mem::take(&mut app.pending_fetches), ["unsubscribed"]);

        // Unsubscribed podcast whose list fails to load: play from the start
        // using the Up Next URL.
        app.apply_episodes(EpisodesLoaded {
            podcast_uuid: "unsubscribed".into(),
            result: Err("nope".into()),
        });
        assert_eq!(
            requests(&mut app),
            [PlayerRequest::Play {
                url: "https://example.com/other.mp3".into(),
                start_at: 0
            }]
        );
        let t = draw(&mut app, 140, 30);
        let screen = format!("{}", t.backend());
        assert!(screen.contains("♪ now"));
        assert!(screen.contains("—"), "unknown podcast name");

        // Enter on the current episode while it plays does nothing.
        app.apply_player_event(PlayerEvent::FileLoaded);
        press(&mut app, KeyCode::Enter);
        assert!(requests(&mut app).is_empty());
    }

    #[test]
    fn up_next_errors_are_shown() {
        let mut app = library();
        app.up_next_last_request = 1;
        app.apply_up_next_synced(UpNextSynced {
            id: 1,
            list: None,
            error: Some("HTTP 500".into()),
        });
        press(&mut app, KeyCode::Char('u'));
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("Couldn't load Up Next: HTTP 500"));
        assert!(app.now_playing.is_none());

        // r retries.
        app.up_next_refresh = false;
        press(&mut app, KeyCode::Char('r'));
        assert!(app.up_next_refresh);

        server_queue(&mut app, vec![]);
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("Your Up Next queue is empty"));

        // A failed edit after loading shows a warning and keeps the queue.
        server_queue(&mut app, vec![queued("a", "uuid-0")]);
        app.apply_up_next_synced(UpNextSynced {
            id: app.up_next_last_request,
            list: None,
            error: Some("offline".into()),
        });
        let t = draw(&mut app, 120, 30);
        assert!(format!("{}", t.backend()).contains("⚠ not synced: offline"));
        assert_eq!(queue_uuids(&app), ["a"]);
    }

    #[test]
    fn up_next_saved_position_is_used_without_fetching() {
        let mut app = library();
        app.up_next_last_request = 1;
        let mut progress = HashMap::new();
        progress.insert(
            "x".to_string(),
            UpNextProgress {
                played_up_to: 1805,
                duration: Some(4831),
            },
        );
        app.apply_up_next_synced(UpNextSynced {
            id: 1,
            list: Some(UpNextList {
                episodes: vec![queued("x", "uuid-1"), queued("y", "uuid-2")],
                progress,
                ..Default::default()
            }),
            error: None,
        });

        // Ready straight away at the saved position; no episode list fetch.
        assert!(app.pending_fetches.is_empty());
        assert_eq!(play_state(&app), Some(playback::PlayState::Ready));
        let t = draw(&mut app, 140, 30);
        assert!(format!("{}", t.backend()).contains("30:05 / 1:20:31"));

        press(&mut app, KeyCode::Char(' '));
        assert_eq!(
            requests(&mut app),
            [PlayerRequest::Play {
                url: "https://example.com/x.mp3".into(),
                start_at: 1805
            }]
        );

        // Pausing later updates the remembered position too.
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Position(1900));
        app.apply_player_event(PlayerEvent::Paused(true));
        assert_eq!(app.up_next_progress["x"].played_up_to, 1900);

        // An edit that fails but leaves a readable queue shows a warning and
        // adopts the server's queue.
        app.up_next_last_request = 2;
        app.apply_up_next_synced(UpNextSynced {
            id: 2,
            list: Some(UpNextList {
                episodes: vec![queued("x", "uuid-1")],
                ..Default::default()
            }),
            error: Some("HTTP 404".into()),
        });
        assert_eq!(queue_uuids(&app), ["x"]);
        assert_eq!(app.up_next_error.as_deref(), Some("HTTP 404"));
    }

    #[test]
    fn arrows_skip() {
        use playback::{SKIP_AHEAD_SECS, SKIP_BACK_SECS};
        let mut app = library();
        app.up_next_last_request = 1;
        app.apply_up_next_synced(UpNextSynced {
            id: 1,
            list: Some(UpNextList {
                episodes: vec![queued("x", "uuid-1"), queued("y", "uuid-2")],
                progress: HashMap::from([(
                    "x".to_string(),
                    UpNextProgress {
                        played_up_to: 15,
                        duration: Some(100),
                    },
                )]),
                ..Default::default()
            }),
            error: None,
        });
        let position = |app: &App| app.now_playing.as_ref().unwrap().position;

        // Before it starts, skipping moves where it will.
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Left);
        assert_eq!(position(&app), 5);
        press(&mut app, KeyCode::Left);
        assert_eq!(position(&app), 0);
        for _ in 0..5 {
            press(&mut app, KeyCode::Right);
        }
        assert_eq!(position(&app), 99);
        assert!(requests(&mut app).is_empty());
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Char(' '));
        assert!(matches!(
            requests(&mut app).as_slice(),
            [PlayerRequest::Play { start_at: 89, .. }]
        ));

        // Not while it's opening.
        press(&mut app, KeyCode::Right);
        assert!(requests(&mut app).is_empty());
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Position(90));

        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Left);
        assert_eq!(
            requests(&mut app),
            [
                PlayerRequest::Skip(SKIP_AHEAD_SECS),
                PlayerRequest::Skip(SKIP_BACK_SECS)
            ]
        );

        // On the grid the plain arrows move, and shifted ones skip.
        press(&mut app, KeyCode::Char('u'));
        let selected = app.cursor.selected;
        press(&mut app, KeyCode::Right);
        assert_eq!(app.cursor.selected, selected + 1);
        assert!(requests(&mut app).is_empty());
        shift(&mut app, KeyCode::Right);
        assert_eq!(app.cursor.selected, selected + 1);
        assert_eq!(requests(&mut app), [PlayerRequest::Skip(SKIP_AHEAD_SECS)]);
    }

    #[test]
    fn skipping_does_not_save_each_time() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        app.apply_player_event(PlayerEvent::FileLoaded);
        let start = app.now_playing.as_ref().unwrap().position;
        app.apply_player_event(PlayerEvent::Position(start + 20));
        saved(&mut app);

        press(&mut app, KeyCode::Right);
        app.apply_player_event(PlayerEvent::Position(start + 50));
        press(&mut app, KeyCode::Right);
        app.apply_player_event(PlayerEvent::Position(start + 80));
        assert!(saved(&mut app).is_empty());
        // 20 seconds had been played, so the save comes after 10 more.
        app.apply_player_event(PlayerEvent::Position(start + 89));
        assert!(saved(&mut app).is_empty());
        app.apply_player_event(PlayerEvent::Position(start + 90));
        assert_eq!(saved(&mut app).len(), 1);
    }

    /// The kind and episode of each queue edit waiting to be sent.
    fn changes(app: &mut App) -> Vec<(&'static str, String)> {
        std::mem::take(&mut app.up_next_changes)
            .into_iter()
            .map(|change| match change {
                UpNextChange::PlayNow(e) => ("now", e.uuid),
                UpNextChange::PlayNext(e) => ("next", e.uuid),
                UpNextChange::PlayLast(e) => ("last", e.uuid),
                UpNextChange::Remove(e) => ("remove", e.uuid),
                UpNextChange::Replace(_) => ("replace", String::new()),
            })
            .collect()
    }

    /// The first podcast's episodes on screen, with two others queued.
    fn episodes_and_queue() -> App {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));
        server_queue(
            &mut app,
            vec![queued("now", "uuid-1"), queued("a", "uuid-2")],
        );
        app
    }

    #[test]
    fn episodes_are_added_to_up_next() {
        let mut app = episodes_and_queue();
        let first = app.selected_episode().unwrap().uuid.clone();
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(queue_uuids(&app), ["now", &first, "a"]);
        press(&mut app, KeyCode::Down);
        let second = app.selected_episode().unwrap().uuid.clone();
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(queue_uuids(&app), ["now", &first, "a", &second]);
        assert_eq!(app.up_next_list()[3].podcast.as_deref(), Some("uuid-0"));
        let screen = format!("{}", draw(&mut app, 200, 30).backend());
        assert!(screen.contains("e last · x unqueue"), "{screen}");
        let place = |uuid: &str| app.up_next_position(uuid);
        assert_eq!((place(&first), place(&second)), (Some(1), Some(3)));

        // Adding it again moves it, and x takes it off.
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(queue_uuids(&app), ["now", &second, &first, "a"]);
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Char('x')); // no longer there
        assert_eq!(queue_uuids(&app), ["now", &first, "a"]);
        assert_eq!(
            changes(&mut app),
            [
                ("next", first),
                ("last", second.clone()),
                ("next", second.clone()),
                ("remove", second)
            ]
        );
        // None of it disturbs the current episode.
        assert_eq!(app.playing_uuid(), Some("now"));
        assert!(requests(&mut app).is_empty());
    }

    #[test]
    fn queue_keys_are_in_the_help_at_any_usual_width() {
        for width in [80, 100, 120, 200] {
            let mut app = episodes_and_queue();
            let screen = format!("{}", draw(&mut app, width, 24).backend());
            assert!(screen.contains("n next · e last · x unqueue"), "{screen}");
            assert!(screen.contains("? help"), "{screen}");
            press(&mut app, KeyCode::Char('u'));
            let screen = format!("{}", draw(&mut app, width, 24).backend());
            assert!(screen.contains("x remove"), "{screen}");
            assert!(screen.contains("? help"), "{screen}");
        }
    }

    #[test]
    fn the_playing_episode_is_not_queued_again() {
        let mut app = episodes_and_queue();
        press(&mut app, KeyCode::Enter);
        let playing = app.playing_uuid().unwrap().to_string();
        changes(&mut app);
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(queue_uuids(&app), [&playing, "now", "a"]);
        assert!(changes(&mut app).is_empty());
    }

    #[test]
    fn adding_to_an_empty_queue_makes_it_current() {
        let mut app = episodes_and_queue();
        app.now_playing = None;
        server_queue(&mut app, vec![]);
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.up_next_list().len(), 1);
        assert_eq!(play_state(&app), Some(playback::PlayState::Ready));
        assert!(requests(&mut app).is_empty(), "doesn't play by itself");
    }

    #[test]
    fn adding_before_the_queue_loads_waits_for_the_server() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));
        press(&mut app, KeyCode::Char('n'));
        assert!(matches!(app.up_next, UpNextState::Loading));
        assert_eq!(changes(&mut app).len(), 1);
    }

    #[test]
    fn x_removes_from_the_up_next_screen() {
        let mut app = library();
        app.apply_episodes(loaded(0));
        app.apply_episodes(loaded(1));
        server_queue(
            &mut app,
            vec![
                queued("now", "uuid-0"),
                queued("a", "uuid-1"),
                queued("b", "uuid-1"),
            ],
        );
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(queue_uuids(&app), ["now", "a"]);
        assert_eq!(app.up_next_screen.as_ref().unwrap().selected, 1);
        assert_eq!(app.playing_uuid(), Some("now"));

        // Removing what's playing goes on to the next.
        press(&mut app, KeyCode::Char(' '));
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Position(20));
        requests(&mut app);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(saved(&mut app).len(), 1);
        assert_eq!(app.playing_uuid(), Some("a"));
        assert!(matches!(
            requests(&mut app).as_slice(),
            [PlayerRequest::TogglePause, PlayerRequest::Play { url, .. }] if url.contains("/a.mp3")
        ));

        // With nothing left it just stops.
        app.apply_player_event(PlayerEvent::FileLoaded);
        press(&mut app, KeyCode::Char('x'));
        assert!(app.now_playing.is_none());
        assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(changes(&mut app).len(), 3);
        let screen = format!("{}", draw(&mut app, 140, 30).backend());
        assert!(screen.contains("Press n or e on an episode"));
    }

    #[test]
    fn removing_a_paused_episode_leaves_the_next_one_ready() {
        let mut app = library();
        app.apply_episodes(loaded(0));
        server_queue(
            &mut app,
            vec![queued("now", "uuid-0"), queued("a", "uuid-0")],
        );
        press(&mut app, KeyCode::Char(' '));
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Paused(true));
        requests(&mut app);
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.playing_uuid(), Some("a"));
        assert_eq!(play_state(&app), Some(playback::PlayState::Ready));
        assert!(requests(&mut app).is_empty());
    }

    /// Two new releases, "r1" of podcast 1 and then "r2" of podcast 2.
    fn releases() -> Vec<NewRelease> {
        [(1, "2026-12-18T00:00:00Z"), (2, "2026-12-17T00:00:00Z")]
            .map(|(i, published)| NewRelease {
                podcast_uuid: format!("uuid-{i}"),
                podcast_title: format!("Podcast {i}"),
                episode: episode(&format!("r{i}"), published, false, PlayingStatus::NotPlayed),
            })
            .into()
    }

    #[test]
    fn new_releases_play_and_queue() {
        let mut app = library();
        server_queue(&mut app, vec![queued("now", "uuid-0")]);
        press(&mut app, KeyCode::Char('N'));
        assert!(std::mem::take(&mut app.new_releases.requested));
        let screen = format!("{}", draw(&mut app, 140, 24).backend());
        assert!(screen.contains("Loading new releases"));
        let mut list = releases();
        let mut archived = list[0].clone();
        archived.episode.uuid = "archived".into();
        archived.episode.archived = true;
        list.insert(0, archived);
        app.apply_new_releases(Ok(list));
        assert_eq!(app.new_releases_list().len(), 2);

        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(queue_uuids(&app), ["now", "r2", "r1"]);
        assert_eq!(app.up_next_list()[1].podcast.as_deref(), Some("uuid-2"));
        for width in [80, 140] {
            let screen = format!("{}", draw(&mut app, width, 24).backend());
            assert!(screen.contains("› New Releases"), "{screen}");
            assert!(screen.contains("Podcast 2") && screen.contains("Episode r2"));
            assert!(screen.contains("n next · e last · x unqueue"), "{screen}");
        }
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(queue_uuids(&app), ["now", "r2"]);

        // Progress shows in the list, and is saved for the right podcast.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.playing_uuid(), Some("r1"));
        assert_eq!(app.now_playing.as_ref().unwrap().podcast_title, "Podcast 1");
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Position(40));
        assert_eq!(app.progress_updates[0].podcast_uuid, "uuid-1");
        let first = &app.new_releases_list()[0].episode;
        assert_eq!(first.status, PlayingStatus::InProgress);
        assert_eq!(first.played_up_to, 40);
    }

    #[test]
    fn new_releases_refresh_in_place() {
        let mut app = library();
        press(&mut app, KeyCode::Char('N'));
        assert!(std::mem::take(&mut app.new_releases.requested));
        // Only one request at a time.
        press(&mut app, KeyCode::Char('r'));
        assert!(!app.new_releases.requested);
        app.apply_new_releases(Err("offline".into()));
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains("offline") && screen.contains("Press r to retry"));

        press(&mut app, KeyCode::Char('r'));
        assert!(std::mem::take(&mut app.new_releases.requested));
        app.apply_new_releases(Ok(releases()));
        press(&mut app, KeyCode::End);

        // The selected episode stays selected when others arrive above it.
        press(&mut app, KeyCode::Char('r'));
        let mut list = releases();
        let mut newer = list[0].clone();
        newer.episode.uuid = "r0".into();
        list.insert(0, newer);
        app.apply_new_releases(Ok(list));
        assert_eq!(app.new_releases.screen.as_ref().unwrap().selected, 2);

        // A failure keeps the list.
        press(&mut app, KeyCode::Char('r'));
        app.apply_new_releases(Err("offline".into()));
        assert_eq!(app.new_releases_list().len(), 3);
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains("not refreshed: offline"));
        app.apply_new_releases(Ok(vec![]));
        for key in [KeyCode::End, KeyCode::Enter, KeyCode::Char('n')] {
            press(&mut app, key);
        }
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains("No new releases"));
    }

    #[test]
    fn new_releases_open_over_other_screens() {
        let mut app = library();
        let screen = format!("{}", draw(&mut app, 80, 24).backend());
        assert!(screen.contains("N new releases"), "{screen}");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('N'));
        press(&mut app, KeyCode::Char('u'));
        // From Up Next, N goes to New Releases rather than closing it.
        press(&mut app, KeyCode::Char('N'));
        assert!(app.up_next_screen.is_none() && app.new_releases.screen.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.new_releases.screen.is_none() && app.episode_screen.is_some());
        press(&mut app, KeyCode::Char('N'));
        press(&mut app, KeyCode::Char('N'));
        assert!(app.new_releases.screen.is_none() && app.episode_screen.is_some());
    }

    /// As the run loop does: hand over the changes waiting to be sent.
    fn send_archives(app: &mut App) -> Vec<(String, String, bool)> {
        let updates = std::mem::take(&mut app.archive.unsent);
        app.archive.unconfirmed.extend(updates.iter().cloned());
        updates
            .into_iter()
            .map(|u| (u.podcast_uuid, u.episode_uuid, u.archived))
            .collect()
    }

    #[test]
    fn archives_from_the_episode_list() {
        let mut app = episodes_and_queue();
        press(&mut app, KeyCode::Char('e')); // e1
        assert_eq!(visible_uuids(&app), ["e1", "e3"]);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(visible_uuids(&app), ["e3"]);
        assert_eq!(app.selected_episode().unwrap().uuid, "e3");
        assert_eq!(queue_uuids(&app), ["now", "a"]);
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Char('a')); // none left
        assert!(visible_uuids(&app).is_empty());

        // With archived episodes on screen, it unarchives.
        press(&mut app, KeyCode::Char('A'));
        let screen = format!("{}", draw(&mut app, 80, 24).backend());
        assert!(screen.contains("a unarchive"), "{screen}");
        press(&mut app, KeyCode::Char('a'));
        let screen = format!("{}", draw(&mut app, 80, 24).backend());
        assert!(screen.contains("· a archive"), "{screen}");
        let change = |uuid: &str, archived| ("uuid-0".into(), uuid.into(), archived);
        assert_eq!(
            send_archives(&mut app),
            [change("e1", true), change("e3", true), change("e1", false)]
        );
    }

    #[test]
    fn archives_from_new_releases() {
        let mut app = library();
        press(&mut app, KeyCode::Char('N'));
        app.apply_new_releases(Ok(releases()));
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.selected_release().unwrap().episode.uuid, "r2");
        assert_eq!(
            send_archives(&mut app),
            [("uuid-1".into(), "r1".into(), true)]
        );
        app.apply_archive_result(Ok(()));
        // The refresh from before still has it.
        app.apply_new_releases(Ok(releases()));
        assert_eq!(app.new_releases_list().len(), 1);
        for _ in 0..2 {
            press(&mut app, KeyCode::Char('a'));
        }
        let screen = format!("{}", draw(&mut app, 80, 24).backend());
        assert!(screen.contains("No new releases"), "{screen}");
    }

    #[test]
    fn archives_from_up_next() {
        let mut app = library();
        app.apply_episodes(loaded(0));
        let mut upload = queued("upload", "");
        upload.podcast = None;
        server_queue(
            &mut app,
            vec![queued("e1", "uuid-0"), queued("e3", "uuid-0"), upload],
        );
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(queue_uuids(&app), ["e3", "upload"]);
        assert_eq!(app.playing_uuid(), Some("e3"), "goes on to the next");
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(queue_uuids(&app), ["e3", "upload"]);
        assert_eq!(
            send_archives(&mut app),
            [("uuid-0".into(), "e1".into(), true)]
        );
        let Some(EpisodeLoad::Loaded(episodes)) = app.episodes_for(0) else {
            panic!("not loaded");
        };
        assert!(episodes[0].archived);
    }

    #[test]
    fn a_failed_archive_is_taken_back() {
        let mut app = library();
        press(&mut app, KeyCode::Char('N'));
        app.apply_new_releases(Ok(releases()));
        press(&mut app, KeyCode::Char('a'));
        send_archives(&mut app);
        app.apply_archive_result(Err("offline".into()));
        assert_eq!(app.new_releases_list().len(), 2);
        // The selection stays on the episode it had moved to.
        assert_eq!(app.selected_release().unwrap().episode.uuid, "r2");
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains("Archiving failed: offline"), "{screen}");

        // Not if it was changed again since.
        app.set_archived("uuid-2", "r2", true);
        app.set_archived("uuid-2", "r2", false);
        send_archives(&mut app);
        app.apply_archive_result(Err("offline".into()));
        assert_eq!(app.new_releases_list().len(), 2);
        app.apply_archive_result(Ok(()));
        assert!(app.archive.error.is_none() && app.archive.unconfirmed.is_empty());
        assert_eq!(app.new_releases_list().len(), 2);
    }

    #[test]
    fn brackets_change_the_speed() {
        let mut app = library().with_speed(Speed::new(1.25).unwrap());
        server_queue(&mut app, vec![queued("now", "uuid-0")]);
        let clock = |app: &mut App| {
            let screen = format!("{}", draw(app, 120, 24).backend());
            let bar = screen.lines().find(|line| line.contains("Queued now — "));
            bar.unwrap().to_string()
        };
        assert!(clock(&mut app).contains(" 1.25x  0:00"));
        press(&mut app, KeyCode::Char(']'));
        press(&mut app, KeyCode::Char('u')); // on any screen
        press(&mut app, KeyCode::Char('['));
        assert!(clock(&mut app).contains(" 1.2x  0:00"));
        press(&mut app, KeyCode::Char('\\'));
        press(&mut app, KeyCode::Char('\\')); // nothing to change
        assert!(!clock(&mut app).contains("x  0:00"));
        let set = |speed| PlayerRequest::SetSpeed(Speed::new(speed).unwrap());
        assert_eq!(requests(&mut app), [set(1.3), set(1.2), set(1.0)]);
    }

    #[test]
    fn help_lists_the_keys_of_the_view() {
        let mut app = library();
        server_queue(&mut app, vec![queued("now", "uuid-0")]);
        // Opens the help, which fits a standard terminal, and closes it.
        let help = |app: &mut App| {
            press(app, KeyCode::Char('?'));
            let screen = format!("{}", draw(app, 80, 24).backend());
            assert!(screen.contains("Keyboard shortcuts"), "{screen}");
            assert!(screen.contains("Queued now"), "{screen}");
            assert!(!screen.contains("scroll"), "{screen}");
            assert!(screen.contains("Quit"), "{screen}");
            press(app, KeyCode::Char('?'));
            assert!(app.help.is_none());
            screen
        };
        let grid = help(&mut app);
        assert!(grid.contains("Open the podcast or folder") && grid.contains("Shift+← →"));
        assert!(!grid.contains("Go back") && !grid.contains("Archive"));

        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));
        let episodes = help(&mut app);
        assert!(episodes.contains("Show archived episodes") && episodes.contains("Go back"));
        assert!(!episodes.contains("Shift+"));
        press(&mut app, KeyCode::Char('A'));
        assert!(help(&mut app).contains("Hide archived episodes"));

        press(&mut app, KeyCode::Char('N'));
        assert!(help(&mut app).contains("Close New Releases"));
        press(&mut app, KeyCode::Char('u'));
        let up_next = help(&mut app);
        assert!(up_next.contains("Shift+↑ ↓ or K J") && up_next.contains("Close Up Next"));
        assert!(up_next.contains("Show New Releases"));
    }

    #[test]
    fn keys_while_the_help_is_open() {
        let mut app = episodes_and_queue();
        press(&mut app, KeyCode::Char('?'));
        // The hidden view is left alone.
        for key in ['a', 'n', 'x', 'A'] {
            press(&mut app, KeyCode::Char(key));
        }
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        assert!(changes(&mut app).is_empty() && send_archives(&mut app).is_empty());
        assert!(requests(&mut app).is_empty());
        assert_eq!(app.episode_screen.as_ref().unwrap().selected, 0);
        // Playback keys still work.
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(requests(&mut app).len(), 1);

        // It scrolls in a small window.
        let screen = format!("{}", draw(&mut app, 80, 12).backend());
        assert!(screen.contains("↑↓ scroll") && !screen.contains("Quit"));
        press(&mut app, KeyCode::End);
        let screen = format!("{}", draw(&mut app, 80, 12).backend());
        assert!(screen.contains("Quit"), "{screen}");
        for (w, h) in [(1, 1), (10, 3), (20, 5)] {
            draw(&mut app, w, h);
        }

        // Esc only closes the help; u goes straight to Up Next.
        press(&mut app, KeyCode::Esc);
        assert!(app.help.is_none() && app.episode_screen.is_some());
        press(&mut app, KeyCode::Char('?'));
        press(&mut app, KeyCode::Char('u'));
        assert!(app.help.is_none() && app.up_next_screen.is_some());
    }

    fn notes(app: &mut App, uuid: &str, result: Result<&str, &str>) {
        app.apply_notes(NotesLoaded {
            episode_uuid: uuid.into(),
            result: result.map(Into::into).map_err(Into::into),
        });
    }

    #[test]
    fn episode_page_shows_details_and_notes() {
        let mut app = episodes_and_queue();
        press(&mut app, KeyCode::Down); // e3
        for close in [KeyCode::Char('i'), KeyCode::Esc] {
            press(&mut app, KeyCode::Char('i'));
            assert!(app.info.is_some() && requests(&mut app).is_empty());
            press(&mut app, close);
            assert!(app.info.is_none() && app.episode_screen.is_some());
        }
        // Fetched once.
        assert_eq!(std::mem::take(&mut app.pending_notes), ["e3"]);

        press(&mut app, KeyCode::Char('i'));
        let show = |app: &mut App| format!("{}", draw(app, 100, 24).backend());
        let screen = show(&mut app);
        for text in [
            "Episode e3",
            "Podcast 0",
            "2026-11-26 · 1h 00m · 40m left",
            "Enter plays this episode now",
            "Loading show notes",
        ] {
            assert!(screen.contains(text), "{text}: {screen}");
        }
        assert!(!screen.contains("in Up Next"), "{screen}");
        notes(&mut app, "e3", Err("offline"));
        assert!(show(&mut app).contains("offline"));
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.pending_notes, ["e3"]);
        let long: String = (0..60).map(|i| format!("<p>Part {i}</p>")).collect();
        notes(&mut app, "e3", Ok(&long));
        let screen = show(&mut app);
        assert!(
            screen.contains("Part 3 ") && screen.contains("scroll · 0%"),
            "{screen}"
        );
        press(&mut app, KeyCode::End);
        let screen = show(&mut app);
        assert!(
            screen.contains("Part 59") && !screen.contains("Part 3 "),
            "{screen}"
        );

        // Its keys work on the episode itself.
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Home);
        assert!(show(&mut app).contains("Number 1 in Up Next"));
        press(&mut app, KeyCode::Char('a'));
        let screen = show(&mut app);
        assert!(
            screen.contains("archived") && screen.contains("a unarchive"),
            "{screen}"
        );
        assert_eq!(send_archives(&mut app).len(), 1);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.playing_uuid(), Some("e3"));
        assert!(matches!(
            requests(&mut app).as_slice(),
            [PlayerRequest::Play { start_at: 1200, .. }]
        ));
        let screen = show(&mut app);
        assert!(
            screen.contains("Playing now") && !screen.contains("Enter plays"),
            "{screen}"
        );

        for (w, h) in [(1, 1), (10, 5), (40, 10)] {
            draw(&mut app, w, h);
        }
        press(&mut app, KeyCode::Char('?'));
        let screen = show(&mut app);
        assert!(
            screen.contains("Play this episode now") && !screen.contains("scroll"),
            "{screen}"
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.info.is_some());
        press(&mut app, KeyCode::Char('u'));
        assert!(app.info.is_none() && app.up_next_screen.is_some());
    }

    #[test]
    fn episode_page_stays_on_its_episode() {
        let mut app = library();
        server_queue(
            &mut app,
            vec![
                queued("now", "uuid-0"),
                queued("a", "uuid-1"),
                queued("b", "uuid-2"),
            ],
        );
        press(&mut app, KeyCode::Char('u'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('i'));
        let screen = format!("{}", draw(&mut app, 100, 24).backend());
        assert!(
            screen.contains("Queued a") && screen.contains("Number 1"),
            "{screen}"
        );
        notes(&mut app, "a", Ok(""));
        let screen = format!("{}", draw(&mut app, 100, 24).backend());
        assert!(screen.contains("no show notes"), "{screen}");

        // The list changes underneath.
        server_queue(
            &mut app,
            vec![queued("now", "uuid-0"), queued("b", "uuid-2")],
        );
        app.up_next_changes.clear();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.playing_uuid(), Some("a"));
        assert_eq!(changes(&mut app), [("now", "a".to_string())]);
    }

    #[test]
    fn sorts_the_grid() {
        let mut app = library();
        // Latest episodes: 0 none, 1 (in News) newest, 3, then 2 and 4.
        for (i, title, latest, added) in [
            (0, "The Zebra", "", "2024"),
            (1, "Beta", "2026-12-09", "2021"),
            (2, "alpha", "2026-12-01", "2022"),
            (3, "Mango", "2026-12-08", "2023"),
            (4, "Apple", "2026-11-01", "2025"),
        ] {
            let podcast = &mut app.podcasts[i].podcast;
            podcast.title = title.into();
            podcast.last_episode_published = Some(latest.into());
            podcast.date_added = Some(added.into());
        }
        app.folders[0].folder.date_added = Some("2020".into());
        let (p, news, empty) = (Item::Podcast, Item::Folder(0), Item::Folder(1));
        let position = [p(0), news, p(3), empty, p(4)];
        assert_eq!(app.items(), position);
        press(&mut app, KeyCode::Char('S')); // not for the user's own order
        assert_eq!(app.items(), position);
        press(&mut app, KeyCode::Right);

        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.items(), [p(4), empty, p(3), news, p(0)]);
        assert_eq!(app.selected_item(), Some(news));
        let screen = format!("{}", draw(&mut app, 120, 30).backend());
        assert!(screen.contains("5 subscriptions · name A–Z"), "{screen}");
        assert!(screen.contains("s sort"), "{screen}");

        // Changing it in a folder keeps the place in both grids.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.items(), [p(2), p(1)]);
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.items(), [p(1), p(2)]);
        assert_eq!(app.selected_item(), Some(p(2)));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.items(), [news, p(3), p(4), p(0), empty]);
        assert_eq!(app.selected_item(), Some(news));
        // Those without an episode stay last.
        press(&mut app, KeyCode::Char('S'));
        assert_eq!(app.items(), [p(4), p(3), news, p(0), empty]);

        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.items(), [p(4), p(0), p(3), news, empty]);
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.items(), position);
    }

    #[test]
    fn sorts_episodes() {
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        let mut list = loaded(0);
        let episodes = list.result.as_mut().unwrap();
        for (episode, (title, duration)) in episodes.iter_mut().zip([
            ("Banana", Some(100)),
            ("cherry", Some(300)),
            ("The Apple", None),
            ("Date", Some(200)),
        ]) {
            (episode.title, episode.duration) = (title.into(), duration);
        }
        app.apply_episodes(list);
        assert_eq!(visible_uuids(&app), ["e1", "e3"]);
        press(&mut app, KeyCode::Down); // e3
        press(&mut app, KeyCode::Char('A'));
        let selected = |app: &App| app.selected_episode().unwrap().uuid.clone();

        press(&mut app, KeyCode::Char('s'));
        assert_eq!(visible_uuids(&app), ["e4", "e3", "e2", "e1"]);
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains("all episodes · oldest first"), "{screen}");
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(visible_uuids(&app), ["e2", "e4", "e1", "e3"]);
        assert_eq!(selected(&app), "e3");
        press(&mut app, KeyCode::Char('S'));
        assert_eq!(visible_uuids(&app), ["e1", "e4", "e2", "e3"]);
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(visible_uuids(&app), ["e3", "e1", "e2", "e4"]);
        assert_eq!(selected(&app), "e3");
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains("all episodes · title A–Z"), "{screen}");

        // Hiding and archiving go by the order on screen.
        press(&mut app, KeyCode::Down); // e1
        press(&mut app, KeyCode::Char('A'));
        assert_eq!(visible_uuids(&app), ["e3", "e1"]);
        assert_eq!(selected(&app), "e1");
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(visible_uuids(&app), ["e1"]);

        // Kept for this podcast, also when it's fetched again.
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('A'));
        assert_eq!(visible_uuids(&app), ["e3", "e1", "e2", "e4"]);
        app.apply_episodes(loaded(0));
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains("title A–Z"), "{screen}");
    }

    #[test]
    fn episodes_start_in_the_order_saved_in_pocket_casts() {
        for (saved, first, label) in [
            (None, "e1", "newest first"),
            (Some(0), "e1", "title A–Z"),
            (Some(1), "e3", "title Z–A"),
            (Some(2), "e3", "oldest first"),
            (Some(3), "e1", "newest first"),
            (Some(4), "e1", "shortest first"),
            (Some(5), "e1", "longest first"),
            (Some(99), "e1", "newest first"),
        ] {
            let mut app = library();
            app.podcasts[0].podcast.episodes_sort_order = saved;
            // Fetched before it's opened.
            app.apply_episodes(loaded(0));
            press(&mut app, KeyCode::Enter);
            assert_eq!(visible_uuids(&app)[0], first, "{label}");
            let screen = format!("{}", draw(&mut app, 120, 24).backend());
            assert!(screen.contains(label), "{screen}");
        }
    }

    #[test]
    fn sorts_new_releases() {
        let mut app = library();
        press(&mut app, KeyCode::Char('N'));
        press(&mut app, KeyCode::Char('s')); // nothing there yet
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Char('S'));
        let mut list = releases();
        list[0].episode.duration = Some(100);
        app.apply_new_releases(Ok(list.clone()));
        let uuids = |app: &App| {
            let list = app.new_releases_list();
            list.iter()
                .map(|r| r.episode.uuid.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(uuids(&app), ["r1", "r2"]); // shortest first
        press(&mut app, KeyCode::Char('S'));
        assert_eq!(uuids(&app), ["r2", "r1"]);
        assert_eq!(app.selected_release().unwrap().episode.uuid, "r1");
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(uuids(&app), ["r1", "r2"]);
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains("2 episodes · podcast A–Z"), "{screen}");
        app.apply_new_releases(Ok(list));
        press(&mut app, KeyCode::Char('S'));
        assert_eq!(uuids(&app), ["r2", "r1"]);
    }

    #[test]
    fn space_is_for_the_bar_and_enter_for_the_selection() {
        let mut app = episodes_and_queue();
        app.resolve_now_playing("uuid-1");
        app.apply_episodes(EpisodesLoaded {
            podcast_uuid: "uuid-1".into(),
            result: Err("offline".into()),
        });
        // The bar says what Space starts, even if the title is too long.
        for width in [80, 100, 160] {
            let screen = format!("{}", draw(&mut app, width, 24).backend());
            assert!(screen.contains("Up Next: Queued now"), "{screen}");
            assert!(screen.contains("· Space to play"), "{screen}");
            app.now_playing.as_mut().unwrap().title = "Queued now ".repeat(20);
            let screen = format!("{}", draw(&mut app, width, 24).backend());
            assert!(screen.contains("… · Space to play"), "{screen}");
            app.now_playing.as_mut().unwrap().title = "Queued now".into();
        }
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.playing_uuid(), Some("now"));
        assert_eq!(requests(&mut app).len(), 1);
        let screen = format!("{}", draw(&mut app, 100, 24).backend());
        assert!(!screen.contains("Up Next:"), "{screen}");

        // The other one stays next.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.playing_uuid(), Some("e1"));
        assert_eq!(queue_uuids(&app), ["e1", "now", "a"]);
        assert!(app.info.is_none());
    }

    #[test]
    fn new_episodes_are_marked() {
        fn set(app: &mut App, i: usize, status: Option<i32>, archived: Option<bool>) -> bool {
            let podcast = &mut app.podcasts[i].podcast;
            podcast.last_episode_uuid = Some("e1".into());
            podcast.last_episode_playing_status = status;
            podcast.last_episode_archived = archived;
            app.has_new_episode(Item::Podcast(i))
        }
        let mut app = library();
        let (news, empty) = (Item::Folder(0), Item::Folder(1));
        assert!(!app.has_new_episode(Item::Podcast(0))); // nothing known
        assert!(!set(&mut app, 1, None, None));
        assert!(!set(&mut app, 1, Some(2), Some(false))); // started
        assert!(!set(&mut app, 1, Some(3), Some(false))); // played
        assert!(!set(&mut app, 1, Some(1), Some(true))); // archived
        assert!(!app.has_new_episode(news));
        assert!(set(&mut app, 1, Some(0), Some(false)));
        assert!(set(&mut app, 1, Some(1), None));
        assert!(app.has_new_episode(news) && !app.has_new_episode(empty));

        // On the title until there's a cover.
        assert!(set(&mut app, 0, Some(1), Some(false)));
        let screen = format!("{}", draw(&mut app, 120, 30).backend());
        assert!(screen.contains("┃● Podcast 0"), "{screen}");
        assert!(screen.contains("● ▸ News"), "{screen}");
        assert!(!screen.contains("● ▸ Empty"), "{screen}");
        app.podcasts[0].art = fake_art(0);
        let badged = draw(&mut app, 120, 30).backend().buffer().clone();
        assert!(!set(&mut app, 0, Some(3), Some(false)));
        let plain = draw(&mut app, 120, 30).backend().buffer().clone();
        let changed = badged.diff(&plain);
        // Only the top right corner of the first tile, which starts at 3, 1.
        assert!(!changed.is_empty());
        let changed: Vec<(u16, u16)> = changed.iter().map(|c| (c.0, c.1)).collect();
        assert!(
            changed
                .iter()
                .all(|(x, y)| (19..24).contains(x) && (2..5).contains(y)),
            "{changed:?}"
        );

        // Nor anywhere if they're turned off.
        assert!(set(&mut app, 0, Some(1), Some(false)));
        let mut app = app.with_badges(false);
        assert_eq!(*draw(&mut app, 120, 30).backend().buffer(), {
            set(&mut app, 0, Some(3), Some(false));
            set(&mut app, 1, Some(3), Some(false));
            draw(&mut app, 120, 30).backend().buffer().clone()
        });
        assert!(!format!("{}", draw(&mut app, 120, 30).backend()).contains('●'));

        // The key turns them back on, and off again, in folders too.
        set(&mut app, 0, Some(1), Some(false));
        set(&mut app, 2, Some(1), Some(false));
        let toggle = |app: &mut App| {
            press(app, KeyCode::Char('*'));
            format!("{}", draw(app, 120, 30).backend())
        };
        assert!(toggle(&mut app).contains("● ▸ News"));
        assert!(!toggle(&mut app).contains('●'));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        assert!(toggle(&mut app).contains("● Podcast 2"));
    }

    #[test]
    fn new_episode_marks_follow_what_happens() {
        let is_new = |app: &App| app.has_new_episode(Item::Podcast(0));
        // Fetching the episodes finds a new one; playing it ends that.
        let mut app = library();
        server_queue(&mut app, vec![]);
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));
        assert!(is_new(&app));
        press(&mut app, KeyCode::Enter);
        app.apply_player_event(PlayerEvent::FileLoaded);
        assert!(is_new(&app));
        app.apply_player_event(PlayerEvent::Position(1));
        app.save_progress();
        assert!(!is_new(&app));

        // So does archiving it, unless that fails.
        let mut app = library();
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('a')); // not the latest
        assert!(is_new(&app));
        press(&mut app, KeyCode::Char('a'));
        assert!(!is_new(&app));
        send_archives(&mut app);
        app.apply_archive_result(Ok(()));
        app.apply_archive_result(Err("offline".into()));
        assert!(is_new(&app));

        // New Releases tell too, but older episodes there don't count.
        let mut app = library();
        let latest = &mut app.podcasts[2].podcast;
        latest.last_episode_uuid = Some("latest".into());
        latest.last_episode_published = Some("2026-12-18T00:00:00Z".into());
        latest.last_episode_playing_status = Some(3);
        app.apply_new_releases(Ok(releases()));
        assert!(app.has_new_episode(Item::Podcast(1)));
        assert!(!app.has_new_episode(Item::Podcast(2)));
    }

    /// An episode image in one color, unlike any cover.
    fn episode_art(uuid: &str) -> ArtFetched {
        let img = image::RgbImage::from_pixel(280, 280, image::Rgb([1, 2, 3]));
        let art = crate::artwork::encode(&Picker::halfblocks(), img.into(), size()).unwrap();
        ArtFetched::Image(uuid.into(), Some(art.plain))
    }

    fn shows_episode_art(app: &mut App, width: u16) -> bool {
        let screen = draw(app, width, 30);
        let cells = screen.backend().buffer().content.iter();
        cells.filter(|cell| cell.bg == Color::Rgb(1, 2, 3)).count() > 100
    }

    #[test]
    fn episode_list_shows_the_selected_episodes_image() {
        let mut app = library();
        app.podcasts[0].art = fake_art(0);
        press(&mut app, KeyCode::Enter);
        draw(&mut app, 120, 30);
        assert_eq!(app.episode_art.missing(), None); // no episodes yet
        app.apply_episodes(loaded(0));
        draw(&mut app, 120, 30);
        let wanted = app.episode_art.missing();
        assert_eq!(wanted, Some(ArtFetch::Links("uuid-0".into())));
        let links = HashMap::from([("e3".to_string(), "https://x/e3.jpg".to_string())]);
        app.episode_art
            .apply(ArtFetched::Links("uuid-0".into(), links));
        assert_eq!(app.episode_art.missing(), None); // e1 has none

        press(&mut app, KeyCode::Down);
        assert!(!shows_episode_art(&mut app, 120));
        let image = ArtFetch::Image {
            episode_uuid: "e3".into(),
            url: "https://x/e3.jpg".into(),
        };
        assert_eq!(app.episode_art.missing(), Some(image.clone()));
        // Not while there's no place for it.
        draw(&mut app, 60, 30);
        assert_eq!(app.episode_art.missing(), None);
        press(&mut app, KeyCode::Char('?'));
        draw(&mut app, 120, 30);
        assert_eq!(app.episode_art.missing(), None);
        press(&mut app, KeyCode::Char('?'));
        draw(&mut app, 120, 30);
        assert_eq!(app.episode_art.missing(), Some(image));

        app.episode_art.apply(episode_art("e3"));
        assert!(shows_episode_art(&mut app, 120));
        assert_eq!(app.episode_art.missing(), None);
        press(&mut app, KeyCode::Up);
        assert!(!shows_episode_art(&mut app, 120));

        // New episodes may come with new images.
        press(&mut app, KeyCode::Char('r'));
        app.apply_episodes(loaded(0));
        draw(&mut app, 120, 30);
        let wanted = app.episode_art.missing();
        assert_eq!(wanted, Some(ArtFetch::Links("uuid-0".into())));
    }

    #[test]
    fn episode_page_shows_the_image() {
        let mut app = library();
        app.podcasts[0].art = fake_art(0);
        press(&mut app, KeyCode::Enter);
        app.apply_episodes(loaded(0));
        press(&mut app, KeyCode::Char('i'));
        let title_at = |app: &mut App, width: u16| {
            let screen = format!("{}", draw(app, width, 30).backend());
            let line = screen.lines().find(|l| l.contains("Episode e1")).unwrap();
            line.chars().take_while(|&c| c != 'E').count()
        };
        // Next to the podcast's cover until it's here.
        let beside = title_at(&mut app, 120);
        assert!(beside > 20, "{beside}");
        assert!(!shows_episode_art(&mut app, 120));
        app.episode_art.apply(episode_art("e1"));
        assert!(shows_episode_art(&mut app, 120));
        assert_eq!(title_at(&mut app, 120), beside);
        // The text gets the room if there's little, or nothing to show.
        assert!(title_at(&mut app, 60) < 10);
        app.podcasts[0].art = Art::Failed;
        app.episode_art = EpisodeArt::new(true);
        assert!(title_at(&mut app, 120) < 10);

        // Turned off, nothing is fetched.
        let mut app = app.with_episode_images(false);
        app.podcasts[0].art = fake_art(0);
        assert!(title_at(&mut app, 120) < 10);
        assert_eq!(app.episode_art.missing(), None);
        press(&mut app, KeyCode::Esc);
        draw(&mut app, 120, 30);
        assert_eq!(app.episode_art.missing(), None);
        if std::env::var("SHOW").is_ok() {
            let mut app = app.with_episode_images(true);
            press(&mut app, KeyCode::Char('i'));
            println!("{}", draw(&mut app, 80, 24).backend());
        }
    }
}
