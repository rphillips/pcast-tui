//! The keyboard shortcuts of the view on screen, shown with `?`.
//!
//! They take the view's place rather than float over it: terminals don't
//! reliably restore cover art that something was drawn on top of.

use crossterm::event::KeyEvent;
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Style, Stylize},
    text::Line,
    widgets::{Block, BorderType, Padding, Paragraph},
};

use super::App;
use pcast_tui::pocketcasts::PlayingStatus;

/// Scroll position, and how far it can go as of the last render.
#[derive(Default)]
pub(super) struct HelpScreen {
    offset: usize,
    page: usize,
    last: usize,
}

/// Keys and what they do.
type Shortcut = (&'static str, &'static str);

const PAGE: Shortcut = (
    "PgUp PgDn Home End g G",
    "Move by page, or to the first or last",
);
const MOVE: Shortcut = ("↑ ↓ or k j", "Move");
const PLAY: Shortcut = ("Enter", "Play the selected episode now");
const INFO: Shortcut = ("i", "Show its details and show notes");
const QUEUE: Shortcut = ("n or e", "Add to Up Next, to play next or at the end");
const UNQUEUE: Shortcut = ("x", "Remove from Up Next");
const ARCHIVE: Shortcut = ("a", "Archive the episode");
const UNARCHIVE: Shortcut = ("a", "Unarchive the episode");
const PLAYED: Shortcut = ("m", "Mark the episode as played");
const UNPLAYED: Shortcut = ("m", "Mark the episode as unplayed");
const SORT: Shortcut = ("s or S", "Change the sort order, or reverse it");
const REFRESH: Shortcut = ("r", "Refresh");

/// What `m` does for an episode.
fn played_key(is_played: bool) -> Shortcut {
    match is_played {
        true => UNPLAYED,
        false => PLAYED,
    }
}

impl App {
    pub(super) fn toggle_help(&mut self) {
        self.help = match self.help {
            Some(_) => None,
            None => Some(HelpScreen::default()),
        };
    }

    /// Keys that only concern the view underneath do nothing meanwhile.
    pub(super) fn handle_help_key(&mut self, key: KeyEvent) {
        if let Some(help) = &mut self.help {
            super::move_in_list(key.code, &mut help.offset, help.page, help.last);
        }
    }

    /// The name of the view, and the keys that work differently elsewhere.
    fn view_shortcuts(&self) -> (&str, Vec<Shortcut>) {
        if self.info.is_some() {
            let archive = match self.info_is_archived() {
                true => UNARCHIVE,
                false => ARCHIVE,
            };
            let keys = vec![
                ("↑ ↓ or k j", "Scroll"),
                (
                    "PgUp PgDn Home End g G",
                    "Scroll by page, or to the top or end",
                ),
                ("Enter", "Play this episode now"),
                QUEUE,
                UNQUEUE,
                archive,
                played_key(self.info_is_played()),
                ("r", "Retry loading the show notes"),
            ];
            ("Episode", keys)
        } else if self.up_next.screen.is_some() {
            let reorder = ("Shift+↑ ↓ or K J", "Move the episode up or down");
            let keys = vec![
                MOVE, PAGE, PLAY, INFO, reorder, UNQUEUE, ARCHIVE, PLAYED, REFRESH,
            ];
            ("Up Next", keys)
        } else if self.new_releases.screen.is_some() {
            let status = self.selected_release().map(|r| r.episode.status);
            let played = played_key(status == Some(PlayingStatus::Played));
            let keys = vec![
                MOVE, PAGE, PLAY, INFO, QUEUE, UNQUEUE, ARCHIVE, played, SORT, REFRESH,
            ];
            ("New Releases", keys)
        } else if let Some(screen) = &self.episode_screen {
            let archive = match self.selected_episode() {
                Some(episode) if episode.archived => UNARCHIVE,
                _ => ARCHIVE,
            };
            let status = self.selected_episode().map(|e| e.status);
            let played = played_key(status == Some(PlayingStatus::Played));
            let archived = match screen.show_archived {
                true => ("A", "Hide archived episodes"),
                false => ("A", "Show archived episodes"),
            };
            let keys = vec![
                MOVE, PAGE, PLAY, INFO, QUEUE, UNQUEUE, archive, played, archived, SORT, REFRESH,
            ];
            ("Episodes", keys)
        } else {
            let keys = vec![
                ("↑ ↓ ← → or k j h l", "Move"),
                PAGE,
                ("Enter", "Open the podcast or folder"),
                SORT,
                match self.badges {
                    true => ("*", "Hide the new episode dots"),
                    false => ("*", "Show the new episode dots"),
                },
            ];
            match self.open_folder {
                Some((idx, _)) => (&self.folders[idx].folder.name, keys),
                None => ("Podcasts", keys),
            }
        }
    }

    /// The keys that work in every view.
    fn general_shortcuts(&self) -> Vec<Shortcut> {
        let in_up_next = self.up_next.screen.is_some();
        let in_new_releases = !in_up_next && self.new_releases.screen.is_some();
        let on_grid = self.on_grid();

        let mut keys = vec![
            ("Space", "Play or pause the episode in the bottom bar"),
            (
                if on_grid { "Shift+← →" } else { "← →" },
                "Skip back 10 seconds, or ahead 30",
            ),
            ("[ ] \\", "Play slower, faster or at normal speed"),
            match in_new_releases {
                true => ("N", "Close New Releases"),
                false => ("N", "Show New Releases"),
            },
            match in_up_next {
                true => ("u", "Close Up Next"),
                false => ("u", "Show Up Next"),
            },
        ];
        if !on_grid || self.open_folder.is_some() {
            let key = match self.info {
                Some(_) => "Esc Backspace or i",
                None => "Esc or Backspace",
            };
            keys.push((key, "Go back"));
        }
        keys.push(("q or Ctrl+C", "Quit"));
        keys
    }

    pub(super) fn render_help(&mut self, f: &mut Frame, area: Rect) {
        let (view, keys) = self.view_shortcuts();
        let title = vec![
            " Keyboard shortcuts ".bold().white(),
            format!("· {view} ").dark_gray(),
        ];
        // The first needs no heading, as the title names the view.
        let sections = [("", keys), ("Anywhere", self.general_shortcuts())];
        let key_w = sections
            .iter()
            .flat_map(|(_, keys)| keys)
            .map(|(key, _)| key.chars().count())
            .max()
            .unwrap_or_default();
        let mut lines = Vec::new();
        for (name, keys) in sections {
            if !name.is_empty() {
                lines.push(Line::from(name.bold()));
            }
            for (key, action) in keys {
                lines.push(Line::from(vec![
                    format!("  {key:<key_w$}  ").yellow(),
                    action.into(),
                ]));
            }
        }

        let Some(help) = &mut self.help else {
            return;
        };
        // Borders, and a column of padding on either side.
        let width = lines.iter().map(Line::width).max().unwrap_or_default() as u16 + 4;
        let height = lines.len() as u16 + 2;
        let [area] = Layout::horizontal([Constraint::Max(width)])
            .flex(Flex::Center)
            .areas(area);
        let [area] = Layout::vertical([Constraint::Max(height)])
            .flex(Flex::Center)
            .areas(area);

        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().dark_gray())
            .padding(Padding::horizontal(1))
            .title(title);
        help.page = usize::from(block.inner(area).height);
        help.last = lines.len().saturating_sub(help.page);
        help.offset = help.offset.min(help.last);
        if help.last > 0 {
            block = block.title_bottom(Line::from(" ↑↓ scroll ").right_aligned());
        }
        let text = Paragraph::new(lines).scroll((help.offset as u16, 0));
        f.render_widget(text.block(block), area);
    }

    pub(super) fn render_help_footer(&self, f: &mut Frame, area: Rect) {
        let help = Line::from(" ? or Esc close · q quit ");
        f.render_widget(help.dark_gray().right_aligned(), area);
    }
}
