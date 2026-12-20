//! Marking episodes as played and unplayed, from every screen that can.

use super::*;
use PlayingStatus::{InProgress, NotPlayed, Played};

fn save(
    podcast: &str,
    uuid: &str,
    position: u64,
    status: PlayingStatus,
) -> (String, String, u64, u64, PlayingStatus) {
    (podcast.into(), uuid.into(), position, 3600, status)
}

/// The status and position of one of the first podcast's episodes.
fn listed(app: &App, uuid: &str) -> (PlayingStatus, u64) {
    let episode = app.listed_episode("uuid-0", uuid).unwrap();
    (episode.status, episode.played_up_to)
}

#[test]
fn marks_from_the_episode_list() {
    let mut app = episodes_and_queue();
    app.podcasts[0].podcast.last_episode_uuid = Some("e1".into());
    app.podcasts[0].podcast.set_latest_status(NotPlayed);
    press(&mut app, KeyCode::Char('e')); // e1
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(screen.contains("· m played"), "{screen}");
    press(&mut app, KeyCode::Char('m'));
    assert_eq!(listed(&app, "e1"), (Played, 0));
    assert_eq!(queue_uuids(&app), ["now", "a"]);
    assert!(!app.podcasts[0].podcast.has_new_episode());
    // It stays on screen and selected.
    assert_eq!(app.selected_episode().unwrap().uuid, "e1");
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(screen.contains("· m unplayed"), "{screen}");

    press(&mut app, KeyCode::Char('m'));
    assert_eq!(listed(&app, "e1"), (NotPlayed, 0));
    assert!(app.podcasts[0].podcast.has_new_episode());
    assert_eq!(
        send_saves(&mut app),
        [
            save("uuid-0", "e1", 3600, Played),
            save("uuid-0", "e1", 0, NotPlayed)
        ]
    );
}

#[test]
fn marks_from_new_releases() {
    let mut app = library();
    press(&mut app, KeyCode::Char('N'));
    app.apply_new_releases(Ok(releases()));
    press(&mut app, KeyCode::Char('r'));
    press(&mut app, KeyCode::Char('m'));
    assert_eq!(send_saves(&mut app), [save("uuid-1", "r1", 3600, Played)]);
    app.apply_sync_result(Ok(()));
    // The refresh from before still has it as unplayed.
    app.apply_new_releases(Ok(releases()));
    let release = app.selected_release().unwrap();
    assert_eq!(
        (release.episode.uuid.as_str(), release.episode.status),
        ("r1", Played)
    );
}

#[test]
fn marks_from_up_next() {
    let mut app = library();
    let mut upload = queued("upload", "");
    upload.podcast = None;
    server_queue(
        &mut app,
        vec![queued("e1", "uuid-0"), queued("e3", "uuid-0"), upload],
    );
    app.apply_episodes(loaded(0));
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Char('m'));
    assert_eq!(queue_uuids(&app), ["e3", "upload"]);
    assert_eq!(app.playing_uuid(), Some("e3"), "goes on to the next");
    // Uploaded files have no podcast to mark them in.
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Char('m'));
    assert_eq!(queue_uuids(&app), ["e3", "upload"]);
    assert_eq!(send_saves(&mut app), [save("uuid-0", "e1", 3600, Played)]);
}

#[test]
fn marks_from_the_episode_page() {
    let mut app = library();
    server_queue(
        &mut app,
        vec![queued("now", "uuid-1"), queued("a", "uuid-2")],
    );
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('i'));
    // Its podcast's episodes haven't been fetched.
    press(&mut app, KeyCode::Char('m'));
    let screen = format!("{}", draw(&mut app, 140, 24).backend());
    assert!(screen.contains("✓ played"), "{screen}");
    assert!(screen.contains("m unplayed"), "{screen}");
    press(&mut app, KeyCode::Char('m'));
    let screen = format!("{}", draw(&mut app, 140, 24).backend());
    assert!(!screen.contains("✓ played"), "{screen}");
    assert_eq!(queue_uuids(&app), ["now"]);
    let statuses: Vec<_> = send_saves(&mut app).into_iter().map(|s| s.4).collect();
    assert_eq!(statuses, [Played, NotPlayed]);
}

#[test]
fn marking_the_playing_episode_goes_on_to_the_next() {
    for queued_too in [true, false] {
        let mut app = episodes_and_queue();
        press(&mut app, KeyCode::Enter); // e1
        app.apply_player_event(PlayerEvent::FileLoaded);
        app.apply_player_event(PlayerEvent::Position(20));
        if !queued_too {
            // Taken off the queue on another device.
            server_queue(&mut app, vec![queued("now", "uuid-1")]);
        }
        requests(&mut app);
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(app.playing_uuid(), Some("now"));
        assert_eq!(requests(&mut app), [PlayerRequest::TogglePause]);
        assert!(app.now_playing.as_ref().unwrap().autoplay);
        // The mark comes last, so that the position can't undo it.
        assert_eq!(
            send_saves(&mut app),
            [
                save("uuid-0", "e1", 20, InProgress),
                save("uuid-0", "e1", 3600, Played)
            ]
        );
        app.apply_player_event(PlayerEvent::Position(60));
        assert!(send_saves(&mut app).is_empty());
    }
}

#[test]
fn a_failed_mark_is_taken_back() {
    let mut app = episodes_and_queue();
    press(&mut app, KeyCode::Down); // e3, partly played
    press(&mut app, KeyCode::Char('m'));
    send_saves(&mut app);
    app.apply_sync_result(Err("offline".into()));
    assert_eq!(listed(&app, "e3"), (InProgress, 1200));
    for screen in ["episodes", "up next"] {
        let shown = format!("{}", draw(&mut app, 140, 24).backend());
        assert!(
            shown.contains("Marking as played failed: offline"),
            "{screen}: {shown}"
        );
        press(&mut app, KeyCode::Char('u'));
    }

    // If both of two fail, it's as it was before the first.
    for _ in 0..2 {
        press(&mut app, KeyCode::Char('m'));
    }
    send_saves(&mut app);
    app.apply_sync_result(Err("offline".into()));
    assert_eq!(listed(&app, "e3"), (NotPlayed, 0), "another is on its way");
    app.apply_sync_result(Err("offline".into()));
    assert_eq!(listed(&app, "e3"), (InProgress, 1200));

    press(&mut app, KeyCode::Char('m'));
    send_saves(&mut app);
    app.apply_sync_result(Ok(()));
    assert_eq!(listed(&app, "e3"), (Played, 0));
    assert!(app.played.error.is_none());
}
