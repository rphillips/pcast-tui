//! The Up Next queue and its screen.

use super::*;

#[test]
fn startup_shows_top_of_up_next_ready_to_play() {
    let mut app = library();
    assert!(app.up_next.refresh, "loads Up Next on startup");

    server_queue(
        &mut app,
        vec![queued("e3", "uuid-0"), queued("x", "uuid-3")],
    );
    // The top episode's saved position comes from its podcast's list.
    assert_eq!(play_state(&app), Some(PlayState::Preparing));
    assert_eq!(std::mem::take(&mut app.pending_fetches), ["uuid-0"]);
    app.apply_episodes(loaded(0));

    assert_eq!(play_state(&app), Some(PlayState::Ready));
    assert!(requests(&mut app).is_empty(), "doesn't play by itself");
    let t = draw(&mut app, 140, 30);
    let screen = format!("{}", t.backend());
    assert!(screen.contains("Queued e3 — Podcast 0"));
    assert!(screen.contains("Space to play"));
    assert!(screen.contains("20:00 / 1:00:00"));

    // Space starts it at the saved position.
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(
        requests(&mut app),
        [PlayerRequest::Play {
            url: "https://example.com/e3.mp3".into(),
            start_at: 1200
        }]
    );
    // Later syncs don't replace what's playing.
    server_queue(&mut app, vec![queued("x", "uuid-3")]);
    assert_eq!(app.playing_uuid(), Some("e3"));
}

#[test]
fn up_next_screen_reorders_queue() {
    let mut app = library();
    server_queue(
        &mut app,
        vec![
            queued("now", "uuid-0"),
            queued("a", "uuid-1"),
            queued("b", "uuid-2"),
            queued("c", "uuid-3"),
        ],
    );
    app.pending_fetches.clear();
    app.up_next.changes.clear();

    press(&mut app, KeyCode::Char('u'));
    let t = draw(&mut app, 140, 30);
    let screen = format!("{}", t.backend());
    assert!(screen.contains("› Up Next"));
    assert!(screen.contains("3 queued"));
    assert!(screen.contains("Queued a"));
    assert!(screen.contains("Podcast 1"));
    assert!(screen.contains("Shift+↑↓/K J reorder"));

    // The current episode can't be moved.
    shift(&mut app, KeyCode::Down);
    assert_eq!(queue_uuids(&app), ["now", "a", "b", "c"]);
    assert!(app.up_next.changes.is_empty());

    // Shift+Down moves "a" below "b" and syncs the whole order.
    press(&mut app, KeyCode::Down);
    shift(&mut app, KeyCode::Down);
    assert_eq!(queue_uuids(&app), ["now", "b", "a", "c"]);
    assert_eq!(app.up_next.screen.as_ref().unwrap().selected, 2);
    // The whole new order is sent, current episode first.
    match app.up_next.changes.as_slice() {
        [UpNextChange::Replace(episodes)] => {
            let order: Vec<&str> = episodes.iter().map(|e| e.uuid.as_str()).collect();
            assert_eq!(order, ["now", "b", "a", "c"]);
        }
        other => panic!("expected one replace, got {other:?}"),
    }

    // K/J work too; nothing moves above the current episode or off the end.
    press(&mut app, KeyCode::Char('K'));
    press(&mut app, KeyCode::Char('K'));
    assert_eq!(queue_uuids(&app), ["now", "a", "b", "c"]);
    press(&mut app, KeyCode::Char('G'));
    shift(&mut app, KeyCode::Down);
    assert_eq!(queue_uuids(&app), ["now", "a", "b", "c"]);
    assert_eq!(app.up_next.changes.len(), 2);

    // A reply to an older sync doesn't undo the newer edit.
    app.up_next.last_request = 5;
    app.apply_up_next_synced(UpNextSynced {
        id: 4,
        list: Some(UpNextList {
            episodes: vec![queued("now", "uuid-0"), queued("b", "uuid-2")],
            ..Default::default()
        }),
        error: None,
    });
    assert_eq!(queue_uuids(&app), ["now", "a", "b", "c"]);

    // u and Esc both close the screen.
    press(&mut app, KeyCode::Char('u'));
    assert!(app.up_next.screen.is_none());
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Esc);
    assert!(app.up_next.screen.is_none());
}

#[test]
fn enter_in_up_next_plays_that_episode_now() {
    let mut app = library();
    app.apply_episodes(loaded(0));
    server_queue(
        &mut app,
        vec![queued("e1", "uuid-0"), queued("other", "unsubscribed")],
    );
    app.up_next.changes.clear();

    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);

    // It moves to the top, as "play now", and plays once prepared.
    assert_eq!(queue_uuids(&app), ["other", "e1"]);
    assert!(matches!(
        app.up_next.changes.as_slice(),
        [UpNextChange::PlayNow(episode)] if episode.uuid == "other"
    ));
    assert_eq!(app.up_next.screen.as_ref().unwrap().selected, 0);
    assert_eq!(std::mem::take(&mut app.pending_fetches), ["unsubscribed"]);

    // Unsubscribed podcast whose list fails to load: play from the start
    // using the Up Next URL.
    app.apply_episodes(EpisodesLoaded {
        podcast_uuid: "unsubscribed".into(),
        result: Err("nope".into()),
    });
    assert_eq!(
        requests(&mut app),
        [PlayerRequest::Play {
            url: "https://example.com/other.mp3".into(),
            start_at: 0
        }]
    );
    let t = draw(&mut app, 140, 30);
    let screen = format!("{}", t.backend());
    assert!(screen.contains("♪ now"));
    assert!(screen.contains("—"), "unknown podcast name");

    // Enter on the current episode while it plays does nothing.
    app.apply_player_event(PlayerEvent::FileLoaded);
    press(&mut app, KeyCode::Enter);
    assert!(requests(&mut app).is_empty());
}

#[test]
fn up_next_errors_are_shown() {
    let mut app = library();
    app.up_next.last_request = 1;
    app.apply_up_next_synced(UpNextSynced {
        id: 1,
        list: None,
        error: Some("HTTP 500".into()),
    });
    press(&mut app, KeyCode::Char('u'));
    let t = draw(&mut app, 120, 30);
    assert!(format!("{}", t.backend()).contains("Couldn't load Up Next: HTTP 500"));
    assert!(app.now_playing.is_none());

    // r retries.
    app.up_next.refresh = false;
    press(&mut app, KeyCode::Char('r'));
    assert!(app.up_next.refresh);

    server_queue(&mut app, vec![]);
    let t = draw(&mut app, 120, 30);
    assert!(format!("{}", t.backend()).contains("Your Up Next queue is empty"));

    // A failed edit after loading shows a warning and keeps the queue.
    server_queue(&mut app, vec![queued("a", "uuid-0")]);
    app.apply_up_next_synced(UpNextSynced {
        id: app.up_next.last_request,
        list: None,
        error: Some("offline".into()),
    });
    let t = draw(&mut app, 120, 30);
    assert!(format!("{}", t.backend()).contains("⚠ not synced: offline"));
    assert_eq!(queue_uuids(&app), ["a"]);
}

#[test]
fn up_next_saved_position_is_used_without_fetching() {
    let mut app = library();
    app.up_next.last_request = 1;
    let mut progress = HashMap::new();
    progress.insert(
        "x".to_string(),
        UpNextProgress {
            played_up_to: 1805,
            duration: Some(4831),
        },
    );
    app.apply_up_next_synced(UpNextSynced {
        id: 1,
        list: Some(UpNextList {
            episodes: vec![queued("x", "uuid-1"), queued("y", "uuid-2")],
            progress,
            ..Default::default()
        }),
        error: None,
    });

    // Ready straight away at the saved position; no episode list fetch.
    assert!(app.pending_fetches.is_empty());
    assert_eq!(play_state(&app), Some(PlayState::Ready));
    let t = draw(&mut app, 140, 30);
    assert!(format!("{}", t.backend()).contains("30:05 / 1:20:31"));

    press(&mut app, KeyCode::Char(' '));
    assert_eq!(
        requests(&mut app),
        [PlayerRequest::Play {
            url: "https://example.com/x.mp3".into(),
            start_at: 1805
        }]
    );

    // Pausing later updates the remembered position too.
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Position(1900));
    app.apply_player_event(PlayerEvent::Paused(true));
    assert_eq!(app.up_next.progress["x"].played_up_to, 1900);

    // An edit that fails but leaves a readable queue shows a warning and
    // adopts the server's queue.
    app.up_next.last_request = 2;
    app.apply_up_next_synced(UpNextSynced {
        id: 2,
        list: Some(UpNextList {
            episodes: vec![queued("x", "uuid-1")],
            ..Default::default()
        }),
        error: Some("HTTP 404".into()),
    });
    assert_eq!(queue_uuids(&app), ["x"]);
    assert_eq!(app.up_next.error.as_deref(), Some("HTTP 404"));
}

#[test]
fn episodes_are_added_to_up_next() {
    let mut app = episodes_and_queue();
    let first = app.selected_episode().unwrap().uuid.clone();
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(queue_uuids(&app), ["now", &first, "a"]);
    press(&mut app, KeyCode::Down);
    let second = app.selected_episode().unwrap().uuid.clone();
    press(&mut app, KeyCode::Char('e'));
    assert_eq!(queue_uuids(&app), ["now", &first, "a", &second]);
    assert_eq!(app.up_next_list()[3].podcast.as_deref(), Some("uuid-0"));
    let screen = format!("{}", draw(&mut app, 200, 30).backend());
    assert!(screen.contains("e last · x unqueue"), "{screen}");
    let place = |uuid: &str| app.up_next_position(uuid);
    assert_eq!((place(&first), place(&second)), (Some(1), Some(3)));

    // Adding it again moves it, and x takes it off.
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(queue_uuids(&app), ["now", &second, &first, "a"]);
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Char('x')); // no longer there
    assert_eq!(queue_uuids(&app), ["now", &first, "a"]);
    assert_eq!(
        changes(&mut app),
        [
            ("next", first),
            ("last", second.clone()),
            ("next", second.clone()),
            ("remove", second)
        ]
    );
    // None of it disturbs the current episode.
    assert_eq!(app.playing_uuid(), Some("now"));
    assert!(requests(&mut app).is_empty());
}

#[test]
fn the_playing_episode_is_not_queued_again() {
    let mut app = episodes_and_queue();
    press(&mut app, KeyCode::Enter);
    let playing = app.playing_uuid().unwrap().to_string();
    changes(&mut app);
    press(&mut app, KeyCode::Char('n'));
    press(&mut app, KeyCode::Char('e'));
    assert_eq!(queue_uuids(&app), [&playing, "now", "a"]);
    assert!(changes(&mut app).is_empty());
}

#[test]
fn adding_to_an_empty_queue_makes_it_current() {
    let mut app = episodes_and_queue();
    app.now_playing = None;
    server_queue(&mut app, vec![]);
    press(&mut app, KeyCode::Char('e'));
    assert_eq!(app.up_next_list().len(), 1);
    assert_eq!(play_state(&app), Some(PlayState::Ready));
    assert!(requests(&mut app).is_empty(), "doesn't play by itself");
}

#[test]
fn adding_before_the_queue_loads_waits_for_the_server() {
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));
    press(&mut app, KeyCode::Char('n'));
    assert!(matches!(app.up_next.state, UpNextState::Loading));
    assert_eq!(changes(&mut app).len(), 1);
}

#[test]
fn x_removes_from_the_up_next_screen() {
    let mut app = library();
    app.apply_episodes(loaded(0));
    app.apply_episodes(loaded(1));
    server_queue(
        &mut app,
        vec![
            queued("now", "uuid-0"),
            queued("a", "uuid-1"),
            queued("b", "uuid-1"),
        ],
    );
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(queue_uuids(&app), ["now", "a"]);
    assert_eq!(app.up_next.screen.as_ref().unwrap().selected, 1);
    assert_eq!(app.playing_uuid(), Some("now"));

    // Removing what's playing goes on to the next.
    press(&mut app, KeyCode::Char(' '));
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Position(20));
    requests(&mut app);
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(saved(&mut app).len(), 1);
    assert_eq!(app.playing_uuid(), Some("a"));
    assert!(matches!(
        requests(&mut app).as_slice(),
        [PlayerRequest::TogglePause, PlayerRequest::Play { url, .. }] if url.contains("/a.mp3")
    ));

    // With nothing left it just stops.
    app.apply_player_event(PlayerEvent::FileLoaded);
    press(&mut app, KeyCode::Char('x'));
    assert!(app.now_playing.is_none());
    assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(changes(&mut app).len(), 3);
    let screen = format!("{}", draw(&mut app, 140, 30).backend());
    assert!(screen.contains("Press n or e on an episode"));
}

#[test]
fn removing_a_paused_episode_leaves_the_next_one_ready() {
    let mut app = library();
    app.apply_episodes(loaded(0));
    server_queue(
        &mut app,
        vec![queued("now", "uuid-0"), queued("a", "uuid-0")],
    );
    press(&mut app, KeyCode::Char(' '));
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Paused(true));
    requests(&mut app);
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Char('x'));
    assert_eq!(app.playing_uuid(), Some("a"));
    assert_eq!(play_state(&app), Some(PlayState::Ready));
    assert!(requests(&mut app).is_empty());
}
