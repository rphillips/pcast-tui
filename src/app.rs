//! Ratatui front end: a scrollable grid of podcast cover art, with folders,
//! a per-podcast episode list, and the Up Next queue.

mod archive;
mod episode_art;
mod episodes;
mod grid;
mod help;
mod info;
mod new_releases;
mod notes;
mod playback;
mod sort;
#[cfg(test)]
mod tests;
mod up_next;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout, Rect, Size},
    style::{Color, Stylize},
    text::{Line, Span},
};
use ratatui_image::{Image, picker::Picker, protocol::Protocol};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;

use crate::artwork::{Cover, FOLDER_COVERS, Job, Loaded, Target};
use crate::player::{self, AudioBackend, BackendKind, PlayerEvent, Speed};
use archive::{Archive, archive_worker, send_archive};
use episode_art::{ArtFetch, EpisodeArt};
use grid::Cursor;
use help::HelpScreen;
use info::{InfoScreen, Notes, NotesLoaded};
use new_releases::NewReleases;
use pcast_tui::pocketcasts::{Client, Episode, Folder, Podcast, UpNextChange, UpNextProgress};
use playback::{NowPlaying, PlayerRequest, ProgressUpdate, progress_worker, send_progress};
use sort::{EpisodeSort, GridSort};
use up_next::{UpNextScreen, UpNextState, UpNextSynced};

/// Width of the cover art in terminal columns.
pub const ART_COLS: u16 = 20;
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
    /// Saves sent but not yet confirmed, oldest first.
    progress_unconfirmed: VecDeque<ProgressUpdate>,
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

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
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
            progress_unconfirmed: VecDeque::new(),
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
        let (sync_req_tx, sync_req_rx) = mpsc::unbounded_channel();
        let (sync_tx, mut sync_rx) = mpsc::unbounded_channel();
        let saver = tokio::spawn(progress_worker(client.clone(), sync_req_rx, sync_tx));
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
                self.progress_unconfirmed.push_back(update.clone());
                let _ = sync_req_tx.send(update);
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
        // Sending a save or archive again does no harm, so include those on
        // their way.
        saver.abort();
        archiver.abort();
        let updates = self.unfinished_saves();
        let changes = std::mem::take(&mut self.up_next_changes);
        let saves = futures::future::join_all(updates.iter().map(|u| send_progress(&client, u)));
        let up_next = async {
            for change in &changes {
                let _ = client.update_up_next(change).await;
            }
        };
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
            self.render_grid_footer(f, footer);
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
}
