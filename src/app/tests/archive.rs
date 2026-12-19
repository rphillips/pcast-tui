//! Archiving and unarchiving, from every screen that can.

use super::*;

#[test]
fn archives_from_the_episode_list() {
    let mut app = episodes_and_queue();
    press(&mut app, KeyCode::Char('e')); // e1
    assert_eq!(visible_uuids(&app), ["e1", "e3"]);
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(visible_uuids(&app), ["e3"]);
    assert_eq!(app.selected_episode().unwrap().uuid, "e3");
    assert_eq!(queue_uuids(&app), ["now", "a"]);
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Char('a')); // none left
    assert!(visible_uuids(&app).is_empty());

    // With archived episodes on screen, it unarchives.
    press(&mut app, KeyCode::Char('A'));
    let screen = format!("{}", draw(&mut app, 80, 24).backend());
    assert!(screen.contains("a unarchive"), "{screen}");
    press(&mut app, KeyCode::Char('a'));
    let screen = format!("{}", draw(&mut app, 80, 24).backend());
    assert!(screen.contains("· a archive"), "{screen}");
    let change = |uuid: &str, archived| ("uuid-0".into(), uuid.into(), archived);
    assert_eq!(
        send_archives(&mut app),
        [change("e1", true), change("e3", true), change("e1", false)]
    );
}

#[test]
fn archives_from_new_releases() {
    let mut app = library();
    press(&mut app, KeyCode::Char('N'));
    app.apply_new_releases(Ok(releases()));
    press(&mut app, KeyCode::Char('r'));
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(app.selected_release().unwrap().episode.uuid, "r2");
    assert_eq!(
        send_archives(&mut app),
        [("uuid-1".into(), "r1".into(), true)]
    );
    app.apply_archive_result(Ok(()));
    // The refresh from before still has it.
    app.apply_new_releases(Ok(releases()));
    assert_eq!(app.new_releases_list().len(), 1);
    for _ in 0..2 {
        press(&mut app, KeyCode::Char('a'));
    }
    let screen = format!("{}", draw(&mut app, 80, 24).backend());
    assert!(screen.contains("No new releases"), "{screen}");
}

#[test]
fn archives_from_up_next() {
    let mut app = library();
    app.apply_episodes(loaded(0));
    let mut upload = queued("upload", "");
    upload.podcast = None;
    server_queue(
        &mut app,
        vec![queued("e1", "uuid-0"), queued("e3", "uuid-0"), upload],
    );
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(queue_uuids(&app), ["e3", "upload"]);
    assert_eq!(app.playing_uuid(), Some("e3"), "goes on to the next");
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(queue_uuids(&app), ["e3", "upload"]);
    assert_eq!(
        send_archives(&mut app),
        [("uuid-0".into(), "e1".into(), true)]
    );
    let Some(EpisodeLoad::Loaded(episodes)) = app.episodes_for(0) else {
        panic!("not loaded");
    };
    assert!(episodes[0].archived);
}

#[test]
fn a_failed_archive_is_taken_back() {
    let mut app = library();
    press(&mut app, KeyCode::Char('N'));
    app.apply_new_releases(Ok(releases()));
    press(&mut app, KeyCode::Char('a'));
    send_archives(&mut app);
    app.apply_archive_result(Err("offline".into()));
    assert_eq!(app.new_releases_list().len(), 2);
    // The selection stays on the episode it had moved to.
    assert_eq!(app.selected_release().unwrap().episode.uuid, "r2");
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(screen.contains("Archiving failed: offline"), "{screen}");

    // Not if it was changed again since.
    app.set_archived("uuid-2", "r2", true);
    app.set_archived("uuid-2", "r2", false);
    send_archives(&mut app);
    app.apply_archive_result(Err("offline".into()));
    assert_eq!(app.new_releases_list().len(), 2);
    app.apply_archive_result(Ok(()));
    assert!(app.archive.error.is_none() && app.archive.unconfirmed.is_empty());
    assert_eq!(app.new_releases_list().len(), 2);
}
