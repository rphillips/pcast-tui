//! The episode page (`i` on an episode): its image, details and show
//! notes. It's shown over the list it was opened from.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
};

use super::episodes::{MIN_WIDTH_FOR_DETAILS, fmt_duration, status_icon};
use super::notes::to_text;
use super::playback::PlayState;
use super::{App, render_art};
use pcast_tui::pocketcasts::{Episode, PlayingStatus, UpNextEpisode};

pub(super) struct InfoScreen {
    episode: UpNextEpisode,
    podcast_title: String,
    /// Scroll position, and how far it can go as of the last render.
    offset: usize,
    page: usize,
    last: usize,
}

/// An episode's show notes, kept for the session.
pub(super) enum Notes {
    Loading,
    Loaded(String),
    Failed(String),
}

pub(super) struct NotesLoaded {
    pub episode_uuid: String,
    /// As HTML.
    pub result: Result<String, String>,
}

impl App {
    pub(super) fn open_info(&mut self, episode: UpNextEpisode, podcast_title: String) {
        self.request_notes(&episode.uuid);
        self.info = Some(InfoScreen {
            episode,
            podcast_title,
            offset: 0,
            page: 1,
            last: 0,
        });
    }

    /// Have the run loop fetch the show notes, unless they're here already.
    fn request_notes(&mut self, episode_uuid: &str) {
        if let Some(Notes::Loading | Notes::Loaded(_)) = self.notes.get(episode_uuid) {
            return;
        }
        self.notes.insert(episode_uuid.to_string(), Notes::Loading);
        self.pending_notes.push(episode_uuid.to_string());
    }

    pub(super) fn apply_notes(&mut self, loaded: NotesLoaded) {
        let notes = match loaded.result {
            Ok(html) => Notes::Loaded(to_text(&html)),
            Err(err) => Notes::Failed(err),
        };
        self.notes.insert(loaded.episode_uuid, notes);
    }

    /// What the fetched lists say about the episode, with its latest state.
    fn info_episode(&self) -> Option<&Episode> {
        let wanted = &self.info.as_ref()?.episode;
        self.listed_episode(wanted.podcast.as_deref()?, &wanted.uuid)
    }

    pub(super) fn info_is_archived(&self) -> bool {
        match (self.info_episode(), &self.info) {
            (Some(episode), _) => episode.archived,
            (None, Some(info)) => self.archive.was_archived(&info.episode.uuid),
            (None, None) => false,
        }
    }

    pub(super) fn info_is_played(&self) -> bool {
        match (self.info_episode(), &self.info) {
            (Some(episode), _) => episode.status == PlayingStatus::Played,
            (None, Some(info)) => self.played.was_played(&info.episode.uuid),
            (None, None) => false,
        }
    }

    pub(super) fn handle_info_key(&mut self, key: KeyEvent) {
        let Some(info) = &mut self.info else {
            return;
        };
        if super::move_in_list(key.code, &mut info.offset, info.page, info.last) {
            return;
        }
        let episode = info.episode.clone();
        match key.code {
            KeyCode::Char('i') => self.info = None,
            KeyCode::Enter => self.play_info_episode(),
            KeyCode::Char(key @ ('n' | 'e')) => self.up_next_add(episode, key == 'e'),
            KeyCode::Char('x') => self.up_next_drop(&episode.uuid),
            KeyCode::Char('a') => {
                // Uploaded files have no podcast, and can't be archived or marked.
                if let Some(podcast) = &episode.podcast {
                    let archived = self.info_is_archived();
                    self.set_archived(podcast, &episode.uuid, !archived);
                }
            }
            KeyCode::Char('m') => {
                if let Some(podcast) = &episode.podcast {
                    let played = self.info_is_played();
                    self.set_played(podcast, &episode.uuid, !played);
                }
            }
            KeyCode::Char('r') => {
                if let Some(podcast) = &episode.podcast {
                    self.episode_art.refresh(podcast);
                }
                self.request_notes(&episode.uuid);
            }
            _ => {}
        }
    }

    fn play_info_episode(&mut self) {
        let Some(info) = &self.info else {
            return;
        };
        let (queued, title) = (info.episode.clone(), info.podcast_title.clone());
        match (self.info_episode().cloned(), &queued.podcast) {
            (Some(episode), Some(podcast)) if self.up_next.screen.is_none() => {
                self.play_episode(podcast, &title, &episode);
            }
            _ => self.up_next_play(queued),
        }
    }

    pub(super) fn render_info(&mut self, f: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dark_gray())
            .title(" Episode ".bold().white());
        let mut inner = block.inner(area).inner(Margin::new(1, 0));
        if area.width >= MIN_WIDTH_FOR_DETAILS && self.episode_art.is_enabled() {
            let (episode, podcast) = match &self.info {
                Some(InfoScreen { episode, .. }) => (&episode.uuid, episode.podcast.as_deref()),
                None => return,
            };
            let podcast = podcast.unwrap_or_default();
            self.episode_art.show(podcast, episode);
            // Without any, the text gets the room.
            if let Some(art) = self.episode_image(podcast, episode) {
                let [left, _, right] = Layout::horizontal([
                    Constraint::Length(self.art_size.width),
                    Constraint::Length(2),
                    Constraint::Fill(1),
                ])
                .areas(inner);
                let height = self.art_size.height.min(left.height);
                render_art(f, Rect { height, ..left }, art);
                inner = right;
            }
        }
        let lines = self.info_lines(usize::from(inner.width));
        let Some(info) = &mut self.info else {
            return;
        };
        info.page = usize::from(inner.height);
        info.last = lines.len().saturating_sub(info.page);
        info.offset = info.offset.min(info.last);
        let block = match info.last {
            0 => block,
            last => {
                let percent = info.offset * 100 / last;
                block.title_bottom(Line::from(format!(" ↑↓ scroll · {percent}% ")).right_aligned())
            }
        };
        let shown: Vec<Line> = lines
            .into_iter()
            .skip(info.offset)
            .take(info.page)
            .collect();
        f.render_widget(block, area);
        f.render_widget(Paragraph::new(shown), inner);
    }

    fn info_lines(&self, width: usize) -> Vec<Line<'static>> {
        let Some(info) = &self.info else {
            return Vec::new();
        };
        let title = info.episode.title.as_deref().unwrap_or("Untitled episode");
        let mut lines: Vec<Line> = Vec::new();
        lines.extend(wrap(title, width).into_iter().map(|l| l.bold().into()));
        let podcast = wrap(&info.podcast_title, width);
        lines.extend(podcast.into_iter().map(|l| l.dark_gray().into()));
        lines.push(Line::default());
        lines.push(self.info_facts());
        if let Some(place) = self.info_place() {
            lines.push(place);
        }
        // Space is for the episode in the bar, which is another one.
        if self
            .playing_uuid()
            .is_some_and(|uuid| uuid != info.episode.uuid)
        {
            lines.push("Enter plays this episode now".dark_gray().into());
        }
        lines.push(Line::default());

        match self.notes.get(&info.episode.uuid) {
            None | Some(Notes::Loading) => lines.push("Loading show notes…".dark_gray().into()),
            Some(Notes::Failed(err)) => {
                let message = format!("Couldn't load the show notes: {err}");
                lines.extend(wrap(&message, width).into_iter().map(|l| l.red().into()));
                lines.push("Press r to retry.".dark_gray().into());
            }
            Some(Notes::Loaded(notes)) if notes.is_empty() => {
                lines.push("This episode has no show notes.".dark_gray().into());
            }
            Some(Notes::Loaded(notes)) => {
                for line in notes.lines() {
                    lines.extend(wrap(line, width).into_iter().map(Line::from));
                }
            }
        }
        lines
    }

    /// Date, length and what the user has done with the episode.
    fn info_facts(&self) -> Line<'static> {
        let Some(info) = &self.info else {
            return Line::default();
        };
        let mut facts: Vec<Span> = Vec::new();
        if let Some(published) = &info.episode.published {
            facts.push(published.get(..10).unwrap_or(published).to_string().into());
        }
        let episode = self.info_episode();
        let progress = self.up_next.progress.get(&info.episode.uuid);
        let duration = match episode {
            Some(episode) => episode.duration,
            None => progress.and_then(|p| p.duration),
        };
        facts.extend(duration.map(|d| fmt_duration(d).into()));
        let left = match episode {
            Some(episode) => episode.remaining(),
            None => progress
                .filter(|p| p.played_up_to > 0)
                .and_then(|p| Some(p.duration?.saturating_sub(p.played_up_to))),
        };
        facts.extend(left.map(|left| format!("{} left", fmt_duration(left)).yellow()));
        if self.info_is_played() {
            facts.push(status_icon(PlayingStatus::Played));
            facts.push("played".into());
        }
        if episode.is_some_and(|e| e.starred) {
            facts.push("★ starred".yellow());
        }
        if self.info_is_archived() {
            facts.push("archived".italic());
        }
        let mut spans = Vec::new();
        for fact in facts {
            // The check mark belongs to the word after it.
            let joined = spans.last().is_none_or(|s: &Span| s.content == "✓");
            if !spans.is_empty() {
                spans.push(if joined {
                    " ".into()
                } else {
                    " · ".dark_gray()
                });
            }
            spans.push(fact);
        }
        spans.into()
    }

    /// Whether the episode is playing or queued.
    fn info_place(&self) -> Option<Line<'static>> {
        let uuid = self.info.as_ref()?.episode.uuid.as_str();
        if let Some(np) = &self.now_playing
            && self.playing_uuid() == Some(uuid)
        {
            let place = match np.state {
                PlayState::Ready => "♪ Current episode, not started",
                _ if np.paused => "♪ Current episode, paused",
                _ => "♪ Playing now",
            };
            return Some(place.green().into());
        }
        match self.up_next_position(uuid)? {
            0 => Some("First in Up Next".green().into()),
            n => Some(format!("Number {n} in Up Next").green().into()),
        }
    }

    pub(super) fn render_info_footer(&self, f: &mut Frame, area: Rect) {
        let archive = match self.info_is_archived() {
            true => "unarchive",
            false => "archive",
        };
        let played = match self.info_is_played() {
            true => "unplayed",
            false => "played",
        };
        let full = format!(
            " ↑↓ scroll · Enter play this · n next · e last · x unqueue · a {archive} · m {played} · Space play/pause current · ←→ skip · [ ] speed · Esc back "
        );
        let short = format!(
            " Enter play · n next · e last · x unqueue · a {archive} · m {played} · Esc back "
        );
        let shorter =
            format!(" Enter play · n next · e last · x unqueue · a {archive} · Esc back ");
        // The page already shows the episode, so only warnings need room.
        let warning = self.save_warning();
        let mut room = area;
        if warning.is_none() {
            room.width = room.width.saturating_add(super::INFO_WIDTH);
        }
        let (help, help_w) =
            super::fitting_help(room, &[&full, &short, &shorter, " Enter play · Esc back "]);
        let [info_area, help_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(help_w)]).areas(area);
        if let Some(warning) = warning {
            f.render_widget(Line::from(warning.red()), info_area);
        }
        f.render_widget(Line::from(help).dark_gray().right_aligned(), help_area);
    }
}

/// Break a line of text to fit `width` columns, between words if possible.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let columns = |text: &str| Span::raw(text).width();
    let mut lines = vec![String::new()];
    let mut used = 0;
    for word in text.split(' ') {
        let word_w = columns(word);
        let line = lines.last_mut().expect("never empty");
        if line.is_empty() && word_w <= width {
            line.push_str(word);
            used = word_w;
        } else if used + 1 + word_w <= width {
            line.push(' ');
            line.push_str(word);
            used += 1 + word_w;
        } else if word_w <= width {
            lines.push(word.to_string());
            used = word_w;
        } else {
            // Too long for any line, like many web addresses.
            if !line.is_empty() {
                lines.push(String::new());
                used = 0;
            }
            for c in word.chars() {
                let c_w = columns(c.encode_utf8(&mut [0; 4]));
                if used + c_w > width && used > 0 {
                    lines.push(String::new());
                    used = 0;
                }
                lines.last_mut().expect("never empty").push(c);
                used += c_w;
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn wraps_text() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("", 7), [""]);
        assert_eq!(
            wrap("a https://x.example b", 8),
            ["a", "https://", "x.exampl", "e b"]
        );
        // Two columns each.
        assert_eq!(wrap("日本語", 5), ["日本", "語"]);
        assert_eq!(wrap("日本", 0), ["日", "本"]);
    }
}
