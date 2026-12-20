//! The Up Next queue: local copy, changes mirrored to the server, and the
//! Up Next screen (`u`).
//!
//! Local edits apply immediately and are queued as `UpNextChange`s for the
//! run loop to send. After each batch of edits the queue is re-read from the
//! server, and that copy replaces the local one if it answers the most recent
//! request (so a slow reply can't undo a newer edit).

use std::collections::HashMap;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Cell, Paragraph, Row, Table, TableState, Wrap},
};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use super::App;
use pcast_tui::pocketcasts::{Client, UpNextChange, UpNextEpisode, UpNextList, UpNextProgress};

/// The queue, and what's needed to keep it in step with the server's.
pub(super) struct UpNext {
    pub state: UpNextState,
    pub screen: Option<UpNextScreen>,
    /// Edits for the run loop to send.
    pub changes: Vec<UpNextChange>,
    /// Ask the server for the queue even without changes (startup, `r`).
    pub refresh: bool,
    /// Id of the newest sync sent.
    pub last_request: u64,
    /// Why the last sync failed, until one succeeds.
    pub error: Option<String>,
    /// Saved positions of queued episodes, from the last read.
    pub progress: HashMap<String, UpNextProgress>,
}

impl Default for UpNext {
    fn default() -> Self {
        Self {
            state: UpNextState::Loading,
            screen: None,
            changes: Vec::new(),
            refresh: true,
            last_request: 0,
            error: None,
            progress: HashMap::new(),
        }
    }
}

pub(super) enum UpNextState {
    Loading,
    Loaded(Vec<UpNextEpisode>),
    Failed(String),
}

pub(super) struct UpNextScreen {
    /// Row in the queue; 0 is the current episode.
    pub selected: usize,
    pub offset: usize,
    pub page: usize,
}

/// A finished sync: edits sent, then the queue re-read. `id` matches the
/// request it answers.
pub(super) struct UpNextSynced {
    pub id: u64,
    /// The queue, if it could be read.
    pub list: Option<UpNextList>,
    /// The first thing that went wrong, if anything.
    pub error: Option<String>,
}

/// Send edits one batch at a time, in order, re-reading the queue after each
/// batch. Ends when the sender of `requests` is gone and all are sent.
pub(super) async fn up_next_worker(
    client: Arc<Client>,
    mut requests: UnboundedReceiver<(u64, Vec<UpNextChange>)>,
    results: UnboundedSender<UpNextSynced>,
) {
    while let Some((id, changes)) = requests.recv().await {
        let mut error = None;
        for change in &changes {
            if let Err(err) = client.update_up_next(change).await {
                error.get_or_insert(err.to_string());
            }
        }
        // Nobody needs it when quitting, and other edits may be waiting.
        if requests.is_closed() {
            continue;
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

impl App {
    /// The queue, current episode first (empty until loaded).
    pub(super) fn up_next_list(&self) -> &[UpNextEpisode] {
        match &self.up_next.state {
            UpNextState::Loaded(list) => list,
            _ => &[],
        }
    }

    /// The local queue for editing. Edits made before the first load still
    /// reach the server; the server's reply then replaces this copy.
    fn up_next_list_mut(&mut self) -> &mut Vec<UpNextEpisode> {
        if !matches!(self.up_next.state, UpNextState::Loaded(_)) {
            self.up_next.state = UpNextState::Loaded(Vec::new());
        }
        match &mut self.up_next.state {
            UpNextState::Loaded(list) => list,
            _ => unreachable!("just set"),
        }
    }

    /// Put an episode at the top of Up Next, as the current episode. The
    /// previous current episode moves down to next.
    pub(super) fn up_next_play_now(&mut self, episode: UpNextEpisode) {
        let list = self.up_next_list_mut();
        list.retain(|e| e.uuid != episode.uuid);
        list.insert(0, episode.clone());
        self.up_next.changes.push(UpNextChange::PlayNow(episode));
    }

    pub(super) fn up_next_remove(&mut self, uuid: &str) {
        let list = self.up_next_list_mut();
        if let Some(pos) = list.iter().position(|e| e.uuid == uuid) {
            let episode = list.remove(pos);
            self.up_next.changes.push(UpNextChange::Remove(episode));
        }
    }

    /// Add an episode after the current one, or at the end if `last`. One
    /// that's already queued moves there; the current episode stays put.
    pub(super) fn up_next_add(&mut self, episode: UpNextEpisode, last: bool) {
        let is_current = self
            .up_next_list()
            .first()
            .is_some_and(|e| e.uuid == episode.uuid);
        if is_current || self.playing_uuid() == Some(episode.uuid.as_str()) {
            return;
        }
        // If the queue hasn't loaded, the server's reply will show it.
        if let UpNextState::Loaded(list) = &mut self.up_next.state {
            list.retain(|e| e.uuid != episode.uuid);
            let at = if last { list.len() } else { list.len().min(1) };
            list.insert(at, episode.clone());
            if list.len() == 1 && self.playing_uuid().is_none() {
                self.prepare_now_playing(&episode, false);
            }
        }
        self.up_next.changes.push(if last {
            UpNextChange::PlayLast(episode)
        } else {
            UpNextChange::PlayNext(episode)
        });
    }

    /// Take an episode off the queue at the user's request. If it's the one
    /// in the player, go on to the next, playing if it was.
    pub(super) fn up_next_drop(&mut self, uuid: &str) {
        if self.up_next_position(uuid).is_none() {
            return;
        }
        let in_player = self
            .now_playing
            .as_ref()
            .is_some_and(|np| np.episode_uuid == uuid);
        if in_player {
            self.save_progress();
        }
        self.up_next_remove(uuid);
        if in_player {
            self.leave_current();
        }
        let last = self.up_next_list().len().saturating_sub(1);
        if let Some(screen) = &mut self.up_next.screen {
            screen.selected = screen.selected.min(last);
        }
    }

    /// Go on from the episode in the player to the top of the queue, playing
    /// if it was.
    pub(super) fn leave_current(&mut self) {
        let playing = self.stop_now_playing();
        if let Some(next) = self.up_next_list().first().cloned() {
            self.prepare_now_playing(&next, playing);
        }
    }

    /// An episode's place in the queue; 0 is the current episode.
    pub(super) fn up_next_position(&self, uuid: &str) -> Option<usize> {
        self.up_next_list().iter().position(|e| e.uuid == uuid)
    }

    /// Move the selected queued episode one place up (-1) or down (+1).
    /// The current episode (row 0) stays put.
    fn up_next_move(&mut self, delta: isize) {
        let Some(screen) = &self.up_next.screen else {
            return;
        };
        let from = screen.selected;
        let len = self.up_next_list().len();
        let Some(to) = from.checked_add_signed(delta) else {
            return;
        };
        if from == 0 || to == 0 || to >= len {
            return;
        }

        let list = self.up_next_list_mut();
        list.swap(from, to);
        // Like the web player: send the whole new order, current first.
        let episodes = list.clone();
        self.up_next.changes.push(UpNextChange::Replace(episodes));
        if let Some(screen) = &mut self.up_next.screen {
            screen.selected = to;
        }
    }

    /// Play an Up Next episode.
    pub(super) fn up_next_play(&mut self, episode: UpNextEpisode) {
        if self.playing_uuid() == Some(episode.uuid.as_str()) {
            // Already current: start it, or resume if paused.
            let start_or_resume = self
                .now_playing
                .as_ref()
                .is_some_and(|np| np.paused || np.state == super::playback::PlayState::Ready);
            if start_or_resume {
                self.toggle_pause();
            }
            return;
        }
        self.save_progress();
        self.up_next_play_now(episode.clone());
        self.prepare_now_playing(&episode, true);
        if let Some(screen) = &mut self.up_next.screen {
            screen.selected = 0;
        }
    }

    pub(super) fn apply_up_next_synced(&mut self, synced: UpNextSynced) {
        // A reply to an older request may predate newer local edits.
        if let Some(list) = synced.list
            && synced.id == self.up_next.last_request
        {
            self.up_next.state = UpNextState::Loaded(list.episodes);
            self.up_next.progress = list.progress;
        }
        match synced.error {
            Some(err) if matches!(self.up_next.state, UpNextState::Loading) => {
                self.up_next.state = UpNextState::Failed(err);
                return;
            }
            Some(err) => self.up_next.error = Some(err),
            None => self.up_next.error = None,
        }

        let len = self.up_next_list().len();
        if let Some(screen) = &mut self.up_next.screen {
            screen.selected = screen.selected.min(len.saturating_sub(1));
        }

        // On startup, show the top of the queue in the now-playing bar.
        if self.now_playing.is_none()
            && let Some(first) = self.up_next_list().first().cloned()
        {
            self.prepare_now_playing(&first, false);
        }
    }

    pub(super) fn toggle_up_next_screen(&mut self) {
        if self.up_next.screen.take().is_none() {
            self.up_next.screen = Some(UpNextScreen {
                selected: 0,
                offset: 0,
                page: 1,
            });
        }
    }

    pub(super) fn handle_up_next_key(&mut self, key: KeyEvent) {
        let len = self.up_next_list().len();
        let Some(screen) = &mut self.up_next.screen else {
            return;
        };
        let last = len.saturating_sub(1);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        match key.code {
            KeyCode::Up if shift => self.up_next_move(-1),
            KeyCode::Down if shift => self.up_next_move(1),
            KeyCode::Char('K') => self.up_next_move(-1),
            KeyCode::Char('J') => self.up_next_move(1),
            KeyCode::Enter => {
                let selected = screen.selected;
                if let Some(episode) = self.up_next_list().get(selected).cloned() {
                    self.up_next_play(episode);
                }
            }
            KeyCode::Char('i') => {
                let selected = screen.selected;
                if let Some(episode) = self.up_next_list().get(selected).cloned() {
                    let podcast = episode.podcast.as_deref().unwrap_or_default();
                    let title = self.podcast_title(podcast);
                    self.open_info(episode, title);
                }
            }
            KeyCode::Char('x') => {
                let selected = screen.selected;
                if let Some(episode) = self.up_next_list().get(selected) {
                    let uuid = episode.uuid.clone();
                    self.up_next_drop(&uuid);
                }
            }
            KeyCode::Char(key @ ('a' | 'm')) => {
                let selected = screen.selected;
                // Uploaded files have no podcast, and can't be archived or
                // marked.
                if let Some(episode) = self.up_next_list().get(selected)
                    && let Some(podcast) = episode.podcast.clone()
                {
                    let uuid = episode.uuid.clone();
                    match key {
                        'a' => self.set_archived(&podcast, &uuid, true),
                        _ => self.set_played(&podcast, &uuid, true),
                    }
                }
            }
            KeyCode::Char('r') => self.up_next.refresh = true,
            code => {
                super::move_in_list(code, &mut screen.selected, screen.page, last);
            }
        }
    }

    pub(super) fn render_up_next(&mut self, f: &mut Frame, area: Rect) {
        let count = self.up_next_list().len();
        let mut title = vec![" Up Next ".bold().white()];
        if count > 1 {
            title.push(format!("· {} queued ", count - 1).dark_gray());
        }
        if let Some(err) = &self.up_next.error {
            title.push(format!("⚠ not synced: {err} ").red());
        }
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dark_gray())
            .title(Line::from(title));
        let inner = block.inner(area);
        f.render_widget(block, area);

        let message = match &self.up_next.state {
            UpNextState::Loading => Some("Loading Up Next…".to_string()),
            UpNextState::Failed(err) => {
                Some(format!("Couldn't load Up Next: {err}\n\nPress r to retry."))
            }
            UpNextState::Loaded(list) if list.is_empty() => Some(
                "Your Up Next queue is empty.\n\nPress n or e on an episode to add it.".to_string(),
            ),
            UpNextState::Loaded(_) => None,
        };
        if let Some(message) = message {
            let [mid] = Layout::vertical([Constraint::Length(3)])
                .flex(Flex::Center)
                .areas(inner);
            f.render_widget(
                Paragraph::new(message)
                    .centered()
                    .dark_gray()
                    .wrap(Wrap { trim: true }),
                mid,
            );
            return;
        }

        let playing = self.playing_uuid().map(str::to_string);
        let rows: Vec<Row> = self
            .up_next_list()
            .iter()
            .enumerate()
            .map(|(i, ep)| {
                let marker = if i == 0 {
                    if playing.as_deref() == Some(ep.uuid.as_str()) {
                        "♪ now".green().bold()
                    } else {
                        "now".green()
                    }
                } else {
                    Span::raw(format!("{i:>3}")).dark_gray()
                };
                let podcast = ep
                    .podcast
                    .as_deref()
                    .and_then(|uuid| self.podcast_index.get(uuid))
                    .map(|&p| self.podcasts[p].podcast.title.as_str())
                    .unwrap_or("—");
                let date = ep
                    .published
                    .as_deref()
                    .map(|p| p.get(..10).unwrap_or(p))
                    .unwrap_or("");
                let row = Row::new([
                    Cell::from(marker),
                    Cell::from(podcast.to_string()).style(Style::new().dark_gray()),
                    Cell::from(ep.title.clone().unwrap_or_default()),
                    Cell::from(date.to_string()).style(Style::new().dark_gray()),
                ]);
                if i == 0 {
                    row.style(Style::new().add_modifier(Modifier::BOLD))
                } else {
                    row
                }
            })
            .collect();

        let table = Table::new(
            rows,
            [
                Constraint::Length(5),
                Constraint::Percentage(25),
                Constraint::Fill(1),
                Constraint::Length(10),
            ],
        )
        .header(
            Row::new(["", "Podcast", "Episode", "Published"])
                .style(Style::new().dark_gray().add_modifier(Modifier::BOLD)),
        )
        .column_spacing(1)
        .row_highlight_style(Style::new().fg(Color::Black).bg(Color::Yellow))
        .highlight_symbol("▶ ");

        let (offset, selected) = self
            .up_next
            .screen
            .as_ref()
            .map_or((0, 0), |s| (s.offset, s.selected));
        let mut state = TableState::default()
            .with_offset(offset)
            .with_selected(Some(selected));
        f.render_stateful_widget(table, inner, &mut state);

        if let Some(screen) = &mut self.up_next.screen {
            screen.offset = state.offset();
            screen.page = usize::from(inner.height.saturating_sub(1)).max(1);
        }
    }

    pub(super) fn render_up_next_footer(&self, f: &mut Frame, area: Rect) {
        let (help, help_w) = super::fitting_help(
            area,
            &[
                " Shift+↑↓/K J reorder · Enter play selected · i info · x remove · a archive · m played · Space play/pause current · ←→ skip · [ ] speed · r refresh · u/Esc back ",
                " Shift+↑↓/K J reorder · Enter play · i info · x remove · a archive · m played · Space play/pause · u/Esc back ",
                " Shift+↑↓/K J reorder · Enter play · i info · x remove · a archive · m played · u/Esc back ",
                " Shift+↑↓ reorder · Enter play · i info · x remove · a archive · m played · u/Esc back ",
                " Enter play · i info · x remove · a archive · m played · u/Esc back ",
                " Enter play · i info · x remove · a archive · m played ",
                " Enter play · x remove · a archive · m played ",
                " Enter play · x remove · a archive ",
            ],
        );
        let [info_area, help_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(help_w)]).areas(area);

        let selected = self
            .up_next
            .screen
            .as_ref()
            .and_then(|s| self.up_next_list().get(s.selected));
        if let Some(warning) = self.change_warning() {
            f.render_widget(Line::from(warning.red()), info_area);
        } else if let Some(ep) = selected {
            let title = ep.title.as_deref().unwrap_or("Untitled episode");
            f.render_widget(Line::from(vec![Span::raw(" "), title.bold()]), info_area);
        }
        f.render_widget(Line::from(help).dark_gray().right_aligned(), help_area);
    }
}
