//! The New Releases screen (`N`): recent episodes of every subscribed
//! podcast in one list.
//!
//! The list is fetched each time the screen opens. Meanwhile, or if that
//! fails, the previous one stays up.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph, Row, TableState, Wrap},
};

use super::App;
use super::episodes::{episode_info, episode_row, episode_table};
use super::playback::up_next_episode;
use super::sort::EpisodeSort;
use pcast_tui::pocketcasts::{NewRelease, PlayingStatus};

#[derive(Default)]
pub(super) struct NewReleases {
    /// Newest first; `None` until first loaded.
    pub list: Option<Vec<NewRelease>>,
    pub sort: EpisodeSort,
    /// Indices into `list`, in the order shown.
    pub order: Vec<usize>,
    pub loading: bool,
    /// Ask the run loop to fetch the list.
    pub requested: bool,
    /// Why the last fetch failed, until one succeeds.
    pub error: Option<String>,
    pub screen: Option<NewReleasesScreen>,
}

pub(super) struct NewReleasesScreen {
    pub selected: usize,
    pub offset: usize,
    pub page: usize,
}

impl App {
    /// The episodes on screen: those that aren't archived.
    pub(super) fn new_releases_list(&self) -> Vec<&NewRelease> {
        let list = self.new_releases.list.as_deref().unwrap_or_default();
        let order = self.new_releases.order.iter();
        order
            .filter_map(|&i| list.get(i))
            .filter(|release| !release.episode.archived)
            .collect()
    }

    pub(super) fn selected_release(&self) -> Option<&NewRelease> {
        let screen = self.new_releases.screen.as_ref()?;
        self.new_releases_list().get(screen.selected).copied()
    }

    /// Select an episode after the list changed, or if it's gone, whatever
    /// took its place.
    pub(super) fn select_release(&mut self, uuid: Option<&str>) {
        let list = self.new_releases_list();
        let last = list.len().saturating_sub(1);
        let position = list
            .iter()
            .position(|r| Some(r.episode.uuid.as_str()) == uuid);
        if let Some(screen) = &mut self.new_releases.screen {
            screen.selected = position.unwrap_or(screen.selected).min(last);
        }
    }

    pub(super) fn toggle_new_releases_screen(&mut self) {
        // Up Next covers it, so there it means "show".
        let covered = self.up_next.screen.take().is_some();
        if self.new_releases.screen.is_some() {
            if !covered {
                self.new_releases.screen = None;
            }
            return;
        }
        self.new_releases.screen = Some(NewReleasesScreen {
            selected: 0,
            offset: 0,
            page: 1,
        });
        self.request_new_releases();
    }

    fn request_new_releases(&mut self) {
        if !self.new_releases.loading {
            self.new_releases.loading = true;
            self.new_releases.requested = true;
        }
    }

    pub(super) fn apply_new_releases(&mut self, result: Result<Vec<NewRelease>, String>) {
        self.new_releases.loading = false;
        let mut list = match result {
            Ok(list) => list,
            Err(err) => {
                self.new_releases.error = Some(err);
                return;
            }
        };
        self.new_releases.error = None;
        self.archive
            .update_fetched(list.iter_mut().map(|release| &mut release.episode));
        self.played
            .update_fetched(list.iter_mut().map(|release| &mut release.episode));
        for release in &list {
            self.update_latest(&release.podcast_uuid, [&release.episode]);
        }
        let selected = self.selected_release().map(|r| r.episode.uuid.clone());
        self.new_releases.list = Some(list);
        self.sort_releases();
        self.select_release(selected.as_deref());
    }

    pub(super) fn handle_new_releases_key(&mut self, key: KeyEvent) {
        let last = self.new_releases_list().len().saturating_sub(1);
        let Some(screen) = &mut self.new_releases.screen else {
            return;
        };
        if super::move_in_list(key.code, &mut screen.selected, screen.page, last) {
            return;
        }
        if key.code == KeyCode::Char('r') {
            self.request_new_releases();
            return;
        }
        if let KeyCode::Char(key @ ('s' | 'S')) = key.code {
            self.change_release_sort(key == 'S');
            return;
        }
        let Some(release) = self.selected_release().cloned() else {
            return;
        };
        match key.code {
            KeyCode::Enter => self.play_episode(
                &release.podcast_uuid,
                &release.podcast_title,
                &release.episode,
            ),
            KeyCode::Char('i') => {
                let episode = up_next_episode(&release.podcast_uuid, &release.episode);
                self.open_info(episode, release.podcast_title);
            }
            KeyCode::Char(key @ ('n' | 'e')) => {
                let episode = up_next_episode(&release.podcast_uuid, &release.episode);
                self.up_next_add(episode, key == 'e');
            }
            KeyCode::Char('x') => self.up_next_drop(&release.episode.uuid),
            KeyCode::Char('a') => {
                self.set_archived(&release.podcast_uuid, &release.episode.uuid, true);
            }
            KeyCode::Char('m') => {
                let played = release.episode.status == PlayingStatus::Played;
                self.set_played(&release.podcast_uuid, &release.episode.uuid, !played);
            }
            _ => {}
        }
    }

    pub(super) fn render_new_releases(&mut self, f: &mut Frame, area: Rect) {
        let count = self.new_releases_list().len();
        let mut title = vec![" New Releases ".bold().white()];
        match (&self.new_releases.list, &self.new_releases.error) {
            (Some(_), _) if self.new_releases.loading => title.push("· refreshing… ".dark_gray()),
            (Some(_), Some(err)) => title.push(format!("⚠ not refreshed: {err} ").red()),
            (Some(_), None) => title.push(format!("· {count} episodes ").dark_gray()),
            (None, _) => {}
        }
        if self.new_releases.list.is_some() {
            let order = self.new_releases.sort.label("podcast");
            title.push(format!("· {order} ").dark_gray());
        }
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dark_gray())
            .title(Line::from(title));
        let inner = block.inner(area);
        f.render_widget(block, area);

        let message = match (&self.new_releases.list, &self.new_releases.error) {
            (Some(_), _) if count == 0 => Some("No new releases.".to_string()),
            (Some(_), _) => None,
            (None, Some(err)) if !self.new_releases.loading => Some(format!(
                "Couldn't load new releases: {err}\n\nPress r to retry."
            )),
            (None, _) => Some("Loading new releases…".to_string()),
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

        let playing = self.playing_uuid();
        let rows: Vec<Row> = self
            .new_releases_list()
            .iter()
            .map(|release| {
                let uuid = release.episode.uuid.as_str();
                let published = release.episode.published.as_deref();
                let date = published.map(|p| self.calendar.relative(p));
                episode_row(
                    &release.episode,
                    date.unwrap_or_default(),
                    Some(&release.podcast_title),
                    playing == Some(uuid),
                    self.up_next_position(uuid),
                )
            })
            .collect();
        let table = episode_table(rows, true);
        let (offset, selected) = self
            .new_releases
            .screen
            .as_ref()
            .map_or((0, 0), |s| (s.offset, s.selected));
        let mut state = TableState::default()
            .with_offset(offset)
            .with_selected(Some(selected));
        f.render_stateful_widget(table, inner, &mut state);

        if let Some(screen) = &mut self.new_releases.screen {
            screen.offset = state.offset();
            // One row is the header.
            screen.page = usize::from(inner.height.saturating_sub(1)).max(1);
        }
    }

    pub(super) fn render_new_releases_footer(&self, f: &mut Frame, area: Rect) {
        let played = match self.selected_release() {
            Some(release) if release.episode.status == PlayingStatus::Played => "unplayed",
            _ => "played",
        };
        let hints = [
            format!(
                " ↑↓ move · Enter play selected · i info · n next · e last · x unqueue · a archive · m {played} · Space play/pause current · ←→ skip · [ ] speed · s sort · r refresh · u up next · Esc back · q quit "
            ),
            format!(
                " Enter play · i info · n next · e last · x unqueue · a archive · m {played} · [ ] speed · s sort · r refresh · u up next · Esc back "
            ),
            format!(
                " Enter play · i info · n next · e last · x unqueue · a archive · m {played} · r refresh · u up next · Esc back "
            ),
            format!(" Enter play · i info · n next · e last · x unqueue · a archive · m {played} "),
            format!(" n next · e last · x unqueue · a archive · m {played} "),
            " n next · e last · x unqueue · a archive ".into(),
        ];
        let (help, help_w) = super::fitting_help(area, &hints.each_ref().map(String::as_str));
        let [info_area, help_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(help_w)]).areas(area);
        let info: Vec<Span> = match (self.save_warning(), self.selected_release()) {
            (Some(warning), _) => vec![warning.red()],
            (None, Some(release)) => episode_info(&release.episode),
            (None, None) => Vec::new(),
        };
        f.render_widget(Line::from(info), info_area);
        f.render_widget(Line::from(help).dark_gray().right_aligned(), help_area);
    }
}
