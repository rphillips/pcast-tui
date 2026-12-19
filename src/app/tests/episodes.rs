//! A podcast's episode list.

use super::*;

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
