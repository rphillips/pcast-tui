//! Tests of the app as a whole: keys in, screens and requests out. This file has
//! what they share.

mod archive;
mod episodes;
mod grid;
mod help;
mod info;
mod new_releases;
mod playback;
mod played;
mod sending;
mod sort;
mod up_next;

use super::dates::Calendar;
use super::episode_art::ArtFetched;
use super::playback::PlayState;
use super::up_next::{UpNextState, UpNextSynced};
use super::*;
use crossterm::event::KeyEvent;
use pcast_tui::pocketcasts::NewRelease;
use pcast_tui::pocketcasts::{
    PlayingStatus, UpNextChange, UpNextEpisode, UpNextList, UpNextProgress,
};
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
    let mut app = App::new(podcasts, folders, size());
    // Noon on 19 December 2026, in UTC: the same on every machine.
    app.calendar = Calendar::fixed("2026-12-19T12:00:00Z", jiff::tz::TimeZone::UTC);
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

fn requests(app: &mut App) -> Vec<PlayerRequest> {
    std::mem::take(&mut app.player_requests)
}

fn play_state(app: &App) -> Option<PlayState> {
    app.now_playing.as_ref().map(|np| np.state.clone())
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
    app.up_next.refresh = false;
    app.up_next.last_request += 1;
    app.up_next.changes.clear();
    let id = app.up_next.last_request;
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

/// The kind and episode of each queue edit waiting to be sent.
fn changes(app: &mut App) -> Vec<(&'static str, String)> {
    std::mem::take(&mut app.up_next.changes)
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

/// As the run loop does: hand over the changes waiting to be sent.
fn send_archives(app: &mut App) -> Vec<(String, String, bool)> {
    let updates = std::mem::take(&mut app.archive.unsent);
    app.archive.unconfirmed.extend(updates.iter().cloned());
    updates
        .into_iter()
        .map(|u| (u.podcast_uuid, u.episode_uuid, u.archived))
        .collect()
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

/// As the run loop does: hand over the progress waiting to be saved.
fn send_saves(app: &mut App) -> Vec<(String, String, u64, u64, PlayingStatus)> {
    let updates = std::mem::take(&mut app.progress_updates);
    app.progress_unconfirmed.extend(updates.iter().cloned());
    updates
        .into_iter()
        .map(|u| {
            let ProgressUpdate {
                podcast_uuid,
                episode_uuid,
                position,
                duration,
                status,
                ..
            } = u;
            (podcast_uuid, episode_uuid, position, duration, status)
        })
        .collect()
}
