//! The New Releases screen.

use super::*;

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
    assert!(app.up_next.screen.is_none() && app.new_releases.screen.is_some());
    press(&mut app, KeyCode::Esc);
    assert!(app.new_releases.screen.is_none() && app.episode_screen.is_some());
    press(&mut app, KeyCode::Char('N'));
    press(&mut app, KeyCode::Char('N'));
    assert!(app.new_releases.screen.is_none() && app.episode_screen.is_some());
}

#[test]
fn recent_releases_are_dated_from_today() {
    let mut app = library();
    press(&mut app, KeyCode::Char('N'));
    let mut list = releases();
    list.push(list[0].clone());
    list[2].episode.uuid = "r3".into();
    list[2].episode.published = Some("2026-12-19T06:00:00Z".into());
    list[1].episode.published = Some("2026-12-10T00:00:00Z".into());
    app.apply_new_releases(Ok(list));
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(screen.contains("6 hours ago"), "{screen}");
    assert!(screen.contains("yesterday"), "{screen}");
    assert!(screen.contains("2026-12-10"), "{screen}");

    // Episode lists keep the date.
    press(&mut app, KeyCode::Char('N'));
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(
        screen.contains("2026-12-10") && !screen.contains("days ago"),
        "{screen}"
    );
}
