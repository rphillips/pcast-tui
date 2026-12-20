//! The now-playing bar, playing, skipping and saving progress.

use super::*;
use crate::app::playback::{SKIP_AHEAD_SECS, SKIP_BACK_SECS};

#[test]
fn enter_plays_episode_and_space_toggles_pause() {
    let mut app = library();
    // Space with nothing playing does nothing.
    press(&mut app, KeyCode::Char(' '));
    assert!(requests(&mut app).is_empty());

    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));

    // e1 is unplayed: starts from the beginning.
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        requests(&mut app),
        [PlayerRequest::Play {
            url: "https://example.com/e1.mp3".into(),
            start_at: 0
        }]
    );
    assert_eq!(play_state(&app), Some(PlayState::Loading));
    assert_eq!(app.playing_uuid(), Some("e1"));

    // Events from the previous file are ignored until the new one loads.
    app.apply_player_event(PlayerEvent::Position(999));
    assert_eq!(app.now_playing.as_ref().unwrap().position, 0);
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Duration(3500));
    app.apply_player_event(PlayerEvent::Position(65));
    let np = app.now_playing.as_ref().unwrap();
    assert_eq!((np.position, np.duration), (65, Some(3500)));

    // Space works from the episode screen and from the grid.
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);
    app.apply_player_event(PlayerEvent::Paused(true));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);

    // The now-playing bar shows on the grid too.
    let t = draw(&mut app, 120, 30);
    let screen = format!("{}", t.backend());
    assert!(screen.contains("⏸ Episode e1 — Podcast 0"));
    assert!(screen.contains("paused"));
    assert!(screen.contains("1:05 / 58:20"));
    assert!(screen.contains("Space play/pause"));
}

#[test]
fn resume_switch_and_finish() {
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));

    // e3 is in progress at 1200s: resumes there.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        requests(&mut app),
        [PlayerRequest::Play {
            url: "https://example.com/e3.mp3".into(),
            start_at: 1200
        }]
    );
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Position(1500));

    // The table marks the playing episode.
    let t = draw(&mut app, 120, 30);
    assert!(format!("{}", t.backend()).contains("♪"));

    // Enter on the same episode while paused resumes rather than restarts.
    app.apply_player_event(PlayerEvent::Paused(true));
    press(&mut app, KeyCode::Enter);
    assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);
    app.apply_player_event(PlayerEvent::Paused(false));
    press(&mut app, KeyCode::Enter);
    assert!(requests(&mut app).is_empty());

    // Switching episodes records local progress on the old one.
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert_eq!(requests(&mut app).len(), 1);
    let Some(EpisodeLoad::Loaded(eps)) = app.episodes_for(0) else {
        panic!("episodes not loaded");
    };
    let e3 = eps.iter().find(|e| e.uuid == "e3").unwrap();
    assert_eq!(e3.played_up_to, 1500);

    // Finishing marks it played, takes it off Up Next, and starts the
    // next episode there (e3, which "play now" pushed down) where it was.
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Finished);
    let Some(EpisodeLoad::Loaded(eps)) = app.episodes_for(0) else {
        panic!("episodes not loaded");
    };
    assert_eq!(eps[0].status, PlayingStatus::Played);
    assert_eq!(app.playing_uuid(), Some("e3"));
    assert_eq!(
        requests(&mut app),
        [PlayerRequest::Play {
            url: "https://example.com/e3.mp3".into(),
            start_at: 1500
        }]
    );
    let queue: Vec<&str> = app.up_next_list().iter().map(|e| e.uuid.as_str()).collect();
    assert_eq!(queue, ["e3"]);

    // When the last one finishes, playback stops.
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Finished);
    assert_eq!(play_state(&app), Some(PlayState::Finished));
    assert_eq!(app.playing_uuid(), None);
    assert!(app.up_next_list().is_empty());
    // Space after finishing does nothing.
    press(&mut app, KeyCode::Char(' '));
    assert!(requests(&mut app).is_empty());
}

#[test]
fn playback_failures_are_shown() {
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(EpisodesLoaded {
        podcast_uuid: "uuid-0".into(),
        result: Ok(vec![
            episode(
                "nourl",
                "2026-12-10T00:00:00Z",
                false,
                PlayingStatus::NotPlayed,
            ),
            episode(
                "e1",
                "2026-12-09T00:00:00Z",
                false,
                PlayingStatus::NotPlayed,
            ),
        ]),
    });

    press(&mut app, KeyCode::Enter);
    assert!(requests(&mut app).is_empty());
    let t = draw(&mut app, 120, 30);
    assert!(format!("{}", t.backend()).contains("✗ Episode nourl"));
    assert!(format!("{}", t.backend()).contains("episode has no audio URL"));

    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(requests(&mut app).len(), 1);
    app.player_failed("couldn't start mpv; is it installed and on PATH?".into());
    let t = draw(&mut app, 140, 30);
    assert!(format!("{}", t.backend()).contains("couldn't start mpv"));

    // The player dying mid-play is reported too.
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Down);
    app.now_playing = None;
    press(&mut app, KeyCode::Enter);
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Exited("mpv exited".into()));
    assert_eq!(
        play_state(&app),
        Some(PlayState::Failed("player stopped: mpv exited".into()))
    );
}

#[test]
fn progress_is_saved_periodically_and_on_pause() {
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));

    // e3 resumes at 1200s. Nothing is saved while loading.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    app.apply_player_event(PlayerEvent::Paused(true));
    assert!(saved(&mut app).is_empty());
    app.apply_player_event(PlayerEvent::Paused(false));
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Duration(3500));

    // Every 30s of playback.
    app.apply_player_event(PlayerEvent::Position(1201));
    app.apply_player_event(PlayerEvent::Position(1229));
    assert!(saved(&mut app).is_empty());
    app.apply_player_event(PlayerEvent::Position(1230));
    assert_eq!(
        saved(&mut app),
        [("e3".into(), 1230, 3500, PlayingStatus::InProgress)]
    );
    app.apply_player_event(PlayerEvent::Position(1259));
    assert!(saved(&mut app).is_empty());
    app.apply_player_event(PlayerEvent::Position(1260));
    assert_eq!(saved(&mut app).len(), 1);

    // On pause, but not on unpause.
    app.apply_player_event(PlayerEvent::Position(1271));
    app.apply_player_event(PlayerEvent::Paused(true));
    assert_eq!(
        saved(&mut app),
        [("e3".into(), 1271, 3500, PlayingStatus::InProgress)]
    );
    app.apply_player_event(PlayerEvent::Paused(false));
    assert!(saved(&mut app).is_empty());

    // On switching episodes: the old one is saved; the new one isn't yet.
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        saved(&mut app),
        [("e3".into(), 1271, 3500, PlayingStatus::InProgress)]
    );
}

#[test]
fn progress_is_saved_on_finish_and_crash() {
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));

    // Finishing marks the episode played at its full length.
    press(&mut app, KeyCode::Enter); // e1
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Duration(3000));
    app.apply_player_event(PlayerEvent::Position(2999));
    saved(&mut app); // the jump from 0 triggers a periodic save
    app.apply_player_event(PlayerEvent::Finished);
    assert_eq!(
        saved(&mut app),
        [("e1".into(), 3000, 3000, PlayingStatus::Played)]
    );
    // It's only saved as played once (e.g. not again on quit).
    app.save_progress();
    assert!(saved(&mut app).is_empty());

    // The player dying mid-episode saves where it got to.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter); // e3
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Position(1210));
    app.apply_player_event(PlayerEvent::Exited("mpv exited".into()));
    assert_eq!(
        saved(&mut app),
        [("e3".into(), 1210, 3600, PlayingStatus::InProgress)]
    );
    // Nothing playing: quitting saves nothing more.
    app.save_progress();
    assert!(saved(&mut app).is_empty());
}

#[test]
fn quitting_saves_what_is_not_confirmed() {
    let mut app = library();
    let save = |uuid: &str, position| ProgressUpdate {
        episode_uuid: uuid.into(),
        podcast_uuid: "uuid-0".into(),
        position,
        duration: 100,
        status: PlayingStatus::InProgress,
        undo: None,
    };
    // Three on their way, of which the first is confirmed, and one to send.
    app.progress_unconfirmed
        .extend([save("e1", 10), save("e1", 20), save("e2", 5)]);
    app.apply_sync_result(Ok(()));
    app.progress_updates = vec![save("e2", 8)];
    assert_eq!(app.unfinished_saves(), [save("e1", 20), save("e2", 8)]);
    // Only once.
    assert!(app.unfinished_saves().is_empty());
}

#[test]
fn failed_saves_are_shown_until_one_succeeds() {
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));
    press(&mut app, KeyCode::Enter);
    app.apply_player_event(PlayerEvent::FileLoaded);

    app.apply_sync_result(Err("HTTP request failed".into()));
    let t = draw(&mut app, 160, 30);
    assert!(format!("{}", t.backend()).contains("⚠ progress not saved: HTTP request failed"));

    app.apply_sync_result(Ok(()));
    let t = draw(&mut app, 160, 30);
    assert!(!format!("{}", t.backend()).contains("progress not saved"));
}

#[test]
fn arrows_skip() {
    let mut app = library();
    app.up_next.last_request = 1;
    app.apply_up_next_synced(UpNextSynced {
        id: 1,
        list: Some(UpNextList {
            episodes: vec![queued("x", "uuid-1"), queued("y", "uuid-2")],
            progress: HashMap::from([(
                "x".to_string(),
                UpNextProgress {
                    played_up_to: 15,
                    duration: Some(100),
                },
            )]),
            ..Default::default()
        }),
        error: None,
    });
    let position = |app: &App| app.now_playing.as_ref().unwrap().position;

    // Before it starts, skipping moves where it will.
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Left);
    assert_eq!(position(&app), 5);
    press(&mut app, KeyCode::Left);
    assert_eq!(position(&app), 0);
    for _ in 0..5 {
        press(&mut app, KeyCode::Right);
    }
    assert_eq!(position(&app), 99);
    assert!(requests(&mut app).is_empty());
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Char(' '));
    assert!(matches!(
        requests(&mut app).as_slice(),
        [PlayerRequest::Play { start_at: 89, .. }]
    ));

    // Not while it's opening.
    press(&mut app, KeyCode::Right);
    assert!(requests(&mut app).is_empty());
    app.apply_player_event(PlayerEvent::FileLoaded);
    app.apply_player_event(PlayerEvent::Position(90));

    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Left);
    assert_eq!(
        requests(&mut app),
        [
            PlayerRequest::Skip(SKIP_AHEAD_SECS),
            PlayerRequest::Skip(SKIP_BACK_SECS)
        ]
    );

    // On the grid the plain arrows move, and shifted ones skip.
    press(&mut app, KeyCode::Char('u'));
    let selected = app.cursor.selected;
    press(&mut app, KeyCode::Right);
    assert_eq!(app.cursor.selected, selected + 1);
    assert!(requests(&mut app).is_empty());
    shift(&mut app, KeyCode::Right);
    assert_eq!(app.cursor.selected, selected + 1);
    assert_eq!(requests(&mut app), [PlayerRequest::Skip(SKIP_AHEAD_SECS)]);
}

#[test]
fn skipping_does_not_save_each_time() {
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    app.apply_player_event(PlayerEvent::FileLoaded);
    let start = app.now_playing.as_ref().unwrap().position;
    app.apply_player_event(PlayerEvent::Position(start + 20));
    saved(&mut app);

    press(&mut app, KeyCode::Right);
    app.apply_player_event(PlayerEvent::Position(start + 50));
    press(&mut app, KeyCode::Right);
    app.apply_player_event(PlayerEvent::Position(start + 80));
    assert!(saved(&mut app).is_empty());
    // 20 seconds had been played, so the save comes after 10 more.
    app.apply_player_event(PlayerEvent::Position(start + 89));
    assert!(saved(&mut app).is_empty());
    app.apply_player_event(PlayerEvent::Position(start + 90));
    assert_eq!(saved(&mut app).len(), 1);
}

#[test]
fn brackets_change_the_speed() {
    let mut app = library().with_speed(Speed::new(1.25).unwrap());
    server_queue(&mut app, vec![queued("now", "uuid-0")]);
    let clock = |app: &mut App| {
        let screen = format!("{}", draw(app, 120, 24).backend());
        let bar = screen.lines().find(|line| line.contains("Queued now — "));
        bar.unwrap().to_string()
    };
    assert!(clock(&mut app).contains(" 1.25x  0:00"));
    press(&mut app, KeyCode::Char(']'));
    press(&mut app, KeyCode::Char('u')); // on any screen
    press(&mut app, KeyCode::Char('['));
    assert!(clock(&mut app).contains(" 1.2x  0:00"));
    press(&mut app, KeyCode::Char('\\'));
    press(&mut app, KeyCode::Char('\\')); // nothing to change
    assert!(!clock(&mut app).contains("x  0:00"));
    let set = |speed| PlayerRequest::SetSpeed(Speed::new(speed).unwrap());
    assert_eq!(requests(&mut app), [set(1.3), set(1.2), set(1.0)]);
}

#[test]
fn space_is_for_the_bar_and_enter_for_the_selection() {
    let mut app = episodes_and_queue();
    app.resolve_now_playing("uuid-1");
    app.apply_episodes(EpisodesLoaded {
        podcast_uuid: "uuid-1".into(),
        result: Err("offline".into()),
    });
    // The bar says what Space starts, even if the title is too long.
    for width in [80, 100, 160] {
        let screen = format!("{}", draw(&mut app, width, 24).backend());
        assert!(screen.contains("Up Next: Queued now"), "{screen}");
        assert!(screen.contains("· Space to play"), "{screen}");
        app.now_playing.as_mut().unwrap().title = "Queued now ".repeat(20);
        let screen = format!("{}", draw(&mut app, width, 24).backend());
        assert!(screen.contains("… · Space to play"), "{screen}");
        app.now_playing.as_mut().unwrap().title = "Queued now".into();
    }
    press(&mut app, KeyCode::Char(' '));
    assert_eq!(app.playing_uuid(), Some("now"));
    assert_eq!(requests(&mut app).len(), 1);
    let screen = format!("{}", draw(&mut app, 100, 24).backend());
    assert!(!screen.contains("Up Next:"), "{screen}");

    // The other one stays next.
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.playing_uuid(), Some("e1"));
    assert_eq!(queue_uuids(&app), ["e1", "now", "a"]);
    assert!(app.info.is_none());
}
