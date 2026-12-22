//! The episode list screen: cover art and details on the left, a table of
//! episodes on the right. Archived episodes are hidden until `A` is pressed.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Cell, Paragraph, Row, Table, TableState, Wrap},
};

use super::playback::up_next_episode;
use super::{App, EpisodeLoad, render_art};
use pcast_tui::pocketcasts::{Episode, PlayingStatus, Podcast};

/// Below this body width the details panel is dropped.
pub(super) const MIN_WIDTH_FOR_DETAILS: u16 = 70;
/// Where the podcast goes in a table that shows it.
const PODCAST_COLUMN: usize = 4;

impl App {
    /// Episodes on screen, honouring the archived filter.
    pub(super) fn visible_episodes(&self) -> Vec<&Episode> {
        let Some(screen) = &self.episode_screen else {
            return Vec::new();
        };
        let mut episodes = self.sorted_episodes();
        episodes.retain(|e| screen.show_archived || !e.archived);
        episodes
    }

    /// All episodes of the podcast on screen, in the chosen order.
    fn sorted_episodes(&self) -> Vec<&Episode> {
        let Some(screen) = &self.episode_screen else {
            return Vec::new();
        };
        match self.episodes_for(screen.podcast) {
            Some(EpisodeLoad::Loaded(episodes)) => {
                let order = screen.order.iter();
                order.filter_map(|&i| episodes.get(i)).collect()
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn selected_episode(&self) -> Option<&Episode> {
        let selected = self.episode_screen.as_ref()?.selected;
        self.visible_episodes().get(selected).copied()
    }

    pub(super) fn handle_episode_key(&mut self, key: KeyEvent) {
        let len = self.visible_episodes().len();
        let Some(screen) = &mut self.episode_screen else {
            return;
        };
        let last = len.saturating_sub(1);
        if super::move_in_list(key.code, &mut screen.selected, screen.page, last) {
            return;
        }
        match key.code {
            KeyCode::Char('A') => self.toggle_archived(),
            KeyCode::Char(key @ ('s' | 'S')) => self.change_episode_sort(key == 'S'),
            KeyCode::Enter => {
                let Podcast { uuid, title, .. } = self.podcasts[screen.podcast].podcast.clone();
                if let Some(episode) = self.selected_episode().cloned() {
                    self.play_episode(&uuid, &title, &episode);
                }
            }
            KeyCode::Char('i') => {
                let Podcast { uuid, title, .. } = &self.podcasts[screen.podcast].podcast;
                let title = title.clone();
                if let Some(episode) = self.selected_episode() {
                    self.open_info(up_next_episode(uuid, episode), title);
                }
            }
            KeyCode::Char(key @ ('n' | 'e')) => {
                let podcast = screen.podcast;
                if let Some(episode) = self.selected_episode() {
                    let uuid = &self.podcasts[podcast].podcast.uuid;
                    let episode = up_next_episode(uuid, episode);
                    self.up_next_add(episode, key == 'e');
                }
            }
            KeyCode::Char('x') => {
                if let Some(uuid) = self.selected_episode().map(|e| e.uuid.clone()) {
                    self.up_next_drop(&uuid);
                }
            }
            KeyCode::Char('a') => {
                let podcast = self.podcasts[screen.podcast].podcast.uuid.clone();
                if let Some(episode) = self.selected_episode() {
                    let (uuid, archived) = (episode.uuid.clone(), episode.archived);
                    self.set_archived(&podcast, &uuid, !archived);
                }
            }
            KeyCode::Char('m') => {
                let podcast = self.podcasts[screen.podcast].podcast.uuid.clone();
                if let Some(episode) = self.selected_episode() {
                    let played = episode.status == PlayingStatus::Played;
                    let uuid = episode.uuid.clone();
                    self.set_played(&podcast, &uuid, !played);
                }
            }
            KeyCode::Char('r') => {
                let podcast = screen.podcast;
                let uuid = &self.podcasts[podcast].podcast.uuid;
                self.episode_art.refresh(uuid);
                self.fetch_episodes(podcast);
            }
            _ => {}
        }
    }

    /// Flip the archived filter, keeping the selection on the same episode or,
    /// if it's now hidden, on the next visible one.
    fn toggle_archived(&mut self) {
        let Some(screen) = &self.episode_screen else {
            return;
        };
        let all = self.sorted_episodes();
        let selected_uuid = self.selected_episode().map(|e| e.uuid.clone());
        let show_archived = !screen.show_archived;
        let position = selected_uuid
            .and_then(|uuid| all.iter().position(|e| e.uuid == uuid))
            .unwrap_or(0);
        let visible = |e: &Episode| show_archived || !e.archived;
        let new_len = all.iter().filter(|e| visible(e)).count();
        let new_selected = all[..position]
            .iter()
            .filter(|e| visible(e))
            .count()
            .min(new_len.saturating_sub(1));

        if let Some(screen) = &mut self.episode_screen {
            screen.show_archived = show_archived;
            screen.selected = new_selected;
        }
    }

    pub(super) fn render_episodes(&mut self, f: &mut Frame, area: Rect) {
        let Some(screen) = &self.episode_screen else {
            return;
        };
        let podcast = screen.podcast;

        let list_area = if area.width >= MIN_WIDTH_FOR_DETAILS {
            let [details, list] = Layout::horizontal([
                Constraint::Length(self.art_size.width + 4),
                Constraint::Fill(1),
            ])
            .areas(area);
            let uuid = self.podcasts[podcast].podcast.uuid.clone();
            if let Some(episode) = self.selected_episode().map(|e| e.uuid.clone()) {
                self.episode_art.show(&uuid, &episode);
            }
            self.render_details(f, details, podcast);
            list
        } else {
            area
        };

        self.render_episode_table(f, list_area);
    }

    fn render_details(&self, f: &mut Frame, area: Rect, podcast: usize) {
        let entry = &self.podcasts[podcast];
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dark_gray());
        let inner = block.inner(area).inner(ratatui::layout::Margin::new(1, 0));
        f.render_widget(block, area);

        let [art_area, _, text_area] = Layout::vertical([
            Constraint::Length(self.art_size.height),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(inner);

        // The podcast's cover if none is selected.
        let episode = self.selected_episode().map_or("", |e| e.uuid.as_str());
        if let Some(art) = self.episode_image(&entry.podcast.uuid, episode) {
            render_art(f, art_area, art);
        }

        let p = &entry.podcast;
        let mut lines = vec![Line::from(p.title.as_str().bold())];
        if !p.author.is_empty() {
            lines.push(Line::from(p.author.as_str()).dark_gray());
        }
        lines.push(Line::default());

        if let Some(EpisodeLoad::Loaded(eps)) = self.episodes_for(podcast) {
            let archived = eps.iter().filter(|e| e.archived).count();
            lines.push(Line::from(format!("{} episodes", eps.len())));
            lines.push(Line::from(format!("{} unarchived", eps.len() - archived)));
            lines.push(Line::from(format!("{archived} archived")).dark_gray());
            lines.push(Line::default());
        }

        lines.push(Line::from(vec![
            status_icon(PlayingStatus::NotPlayed),
            " new  ".dark_gray(),
            status_icon(PlayingStatus::InProgress),
            " started".dark_gray(),
        ]));
        lines.push(Line::from(vec![
            status_icon(PlayingStatus::Played),
            " played  ".dark_gray(),
            "★".yellow(),
            " starred".dark_gray(),
        ]));

        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), text_area);
    }

    fn render_episode_table(&mut self, f: &mut Frame, area: Rect) {
        let Some(screen) = &self.episode_screen else {
            return;
        };
        let show_archived = screen.show_archived;
        let filter = if show_archived {
            "all episodes"
        } else {
            "unarchived episodes"
        };
        let order = self.episode_sort(screen.podcast).label("title");
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dark_gray())
            .title(Line::from(vec![
                format!(" {filter} ").bold().white(),
                format!("· {order} ").dark_gray(),
            ]));
        let inner = block.inner(area);
        f.render_widget(block, area);

        let load = self.episodes_for(screen.podcast);
        let message = match load {
            None | Some(EpisodeLoad::Loading) => Some("Loading episodes…".to_string()),
            Some(EpisodeLoad::Failed(err)) => Some(format!(
                "Couldn't load episodes: {err}\n\nPress r to retry."
            )),
            Some(EpisodeLoad::Loaded(all)) if self.visible_episodes().is_empty() => {
                Some(if all.is_empty() {
                    "This podcast has no episodes.".to_string()
                } else {
                    "No unarchived episodes.\n\nPress A to show archived episodes.".to_string()
                })
            }
            Some(EpisodeLoad::Loaded(_)) => None,
        };
        if let Some(message) = message {
            let [mid] = Layout::vertical([Constraint::Length(3)])
                .flex(ratatui::layout::Flex::Center)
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

        let (offset, selected) = (screen.offset, screen.selected);
        let playing = self.playing_uuid();
        let rows: Vec<Row> = self
            .visible_episodes()
            .into_iter()
            .map(|ep| {
                let playing = playing == Some(ep.uuid.as_str());
                let date = ep.published.as_deref().map(|p| self.calendar.date(p));
                let queued = self.up_next_position(&ep.uuid);
                episode_row(ep, date.unwrap_or_default(), None, playing, queued)
            })
            .collect();
        let table = episode_table(rows, false);
        let mut state = TableState::default()
            .with_offset(offset)
            .with_selected(Some(selected));
        f.render_stateful_widget(table, inner, &mut state);

        if let Some(screen) = &mut self.episode_screen {
            screen.offset = state.offset();
            // One row is the header.
            screen.page = usize::from(inner.height.saturating_sub(1)).max(1);
        }
    }

    pub(super) fn render_episodes_footer(&self, f: &mut Frame, area: Rect) {
        let show_archived = self
            .episode_screen
            .as_ref()
            .is_some_and(|s| s.show_archived);
        let archived = if show_archived { "hide" } else { "show" };
        let archive = match self.selected_episode() {
            Some(episode) if episode.archived => "unarchive",
            _ => "archive",
        };
        let played = match self.selected_episode() {
            Some(episode) if episode.status == PlayingStatus::Played => "unplayed",
            _ => "played",
        };
        let full = format!(
            " ↑↓ move · Enter play selected · i info · n next · e last · x unqueue · a {archive} · m {played} · Space play/pause current · ←→ skip · [ ] speed · s sort · A {archived} archived · r refresh · u up next · Esc back · q quit "
        );
        let short = format!(
            " Enter play · i info · n next · e last · x unqueue · a {archive} · m {played} · A {archived} archived · u up next · Esc back "
        );
        let medium = format!(
            " Enter play · i info · n next · e last · x unqueue · a {archive} · m {played} · [ ] speed · s sort · A {archived} archived · u up next · Esc back "
        );
        let brief = format!(
            " Enter play · i info · n next · e last · x unqueue · a {archive} · m {played} "
        );
        let shorter = format!(" n next · e last · x unqueue · a {archive} · m {played} ");
        let shortest = format!(" n next · e last · x unqueue · a {archive} ");
        let texts: [&str; 6] = [&full, &medium, &short, &brief, &shorter, &shortest];
        let (help, help_w) = super::fitting_help(area, &texts);
        let [info_area, help_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(help_w)]).areas(area);

        if let Some(ep) = self.selected_episode() {
            let mut spans = episode_info(ep);
            if let Some(warning) = self.save_warning() {
                spans = vec![warning.red()];
            }
            f.render_widget(Line::from(spans), info_area);
        }
        f.render_widget(Line::from(help).dark_gray().right_aligned(), help_area);
    }
}

/// A table of `episode_row`s.
pub(super) fn episode_table(rows: Vec<Row>, with_podcast: bool) -> Table {
    let mut widths = vec![
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(4),
        // Lists of several podcasts (New Releases) say "23 hours ago".
        Constraint::Length(if with_podcast { 12 } else { 10 }),
        Constraint::Fill(1),
        Constraint::Length(11),
    ];
    let mut header = vec![
        Cell::from(""),
        Cell::from(""),
        Cell::from("Next"),
        Cell::from("Published"),
        Cell::from("Title"),
        Cell::from(Line::from("Length").right_aligned()),
    ];
    if with_podcast {
        widths.insert(PODCAST_COLUMN, Constraint::Percentage(25));
        header.insert(PODCAST_COLUMN, Cell::from("Podcast"));
    }
    Table::new(rows, widths)
        .header(Row::new(header).style(Style::new().dark_gray().add_modifier(Modifier::BOLD)))
        .column_spacing(1)
        .row_highlight_style(Style::new().fg(Color::Black).bg(Color::Yellow))
        .highlight_symbol("▶ ")
}

/// The title and time left, for the footer.
pub(super) fn episode_info(ep: &Episode) -> Vec<Span<'_>> {
    let mut spans = vec![Span::raw(" "), ep.title.as_str().bold()];
    if let Some(remaining) = ep.remaining() {
        spans.push(format!(" — {} left", fmt_duration(remaining)).yellow());
    }
    spans
}

pub(super) fn status_icon(status: PlayingStatus) -> Span<'static> {
    match status {
        PlayingStatus::NotPlayed => "●".cyan(),
        PlayingStatus::InProgress => "◐".yellow(),
        PlayingStatus::Played => "✓".dark_gray(),
    }
}

/// `date` is when it was published, as shown. `queued` is the episode's place
/// in Up Next, where 0 is the current one. Lists of more than one podcast show
/// which it is.
pub(super) fn episode_row<'a>(
    ep: &'a Episode,
    date: String,
    podcast: Option<&'a str>,
    playing: bool,
    queued: Option<usize>,
) -> Row<'a> {
    let length = match (ep.remaining(), ep.duration) {
        (Some(left), _) => format!("{} left", fmt_duration(left)),
        (None, Some(d)) => fmt_duration(d),
        (None, None) => String::new(),
    };

    let mut title = vec![Span::raw(ep.title.as_str())];
    if ep.archived {
        title.push(" · archived".italic());
    }

    let style = if ep.archived || ep.status == PlayingStatus::Played {
        Style::new().dark_gray()
    } else {
        Style::new()
    };

    let mut cells = vec![
        Cell::from(if playing {
            "♪".green().bold()
        } else {
            status_icon(ep.status)
        }),
        Cell::from(if ep.starred {
            "★".yellow()
        } else {
            "".into()
        }),
        Cell::from(match queued {
            Some(0) => "now".green(),
            Some(n) => format!("{n:>3}").green(),
            None => "".into(),
        }),
        Cell::from(date),
        Cell::from(Line::from(title)),
        Cell::from(Line::from(length).right_aligned()),
    ];
    if let Some(podcast) = podcast {
        let cell = Cell::from(podcast).style(Style::new().dark_gray());
        cells.insert(PODCAST_COLUMN, cell);
    }
    Row::new(cells).style(style)
}

/// "1h 03m", "52m" or "45s".
pub(super) fn fmt_duration(secs: u64) -> String {
    let (h, m) = (secs / 3600, (secs % 3600) / 60);
    match (h, m) {
        (0, 0) => format!("{secs}s"),
        (0, m) => format!("{m}m"),
        (h, m) => format!("{h}h {m:02}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(fmt_duration(45), "45s");
        assert_eq!(fmt_duration(52 * 60 + 10), "52m");
        assert_eq!(fmt_duration(3600 + 3 * 60), "1h 03m");
    }
}
