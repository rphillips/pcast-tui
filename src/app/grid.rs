//! The cover grid: every podcast and folder, or the podcasts in one folder.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::{
    Frame,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
};

use super::{App, Art, FOLDER_COLOR, Item, fitting_help, render_art, truncate};

/// Horizontal gap between tiles.
const GAP: u16 = 1;

/// Selection and scroll position within one grid.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Cursor {
    pub selected: usize,
    pub scroll_row: usize,
}

impl App {
    /// Whether a podcast, or any in a folder, has a new episode.
    pub(super) fn has_new_episode(&self, item: Item) -> bool {
        match item {
            Item::Podcast(i) => self.podcasts[i].podcast.has_new_episode(),
            Item::Folder(f) => {
                let mut items = self.folders[f].items.iter();
                items.any(|&item| self.has_new_episode(item))
            }
        }
    }

    /// Tiles in the grid currently on screen.
    pub(super) fn items(&self) -> &[Item] {
        match self.open_folder {
            Some((f, _)) => &self.folders[f].items,
            None => &self.root,
        }
    }

    pub(super) fn selected_item(&self) -> Option<Item> {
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

    pub(super) fn handle_grid_key(&mut self, key: KeyEvent) {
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

    pub(super) fn render_grid(&mut self, f: &mut Frame, area: Rect) {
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

    pub(super) fn render_grid_footer(&self, f: &mut Frame, area: Rect) {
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
