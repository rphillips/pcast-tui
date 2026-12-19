//! The episode page.

use super::*;

fn notes(app: &mut App, uuid: &str, result: Result<&str, &str>) {
    app.apply_notes(NotesLoaded {
        episode_uuid: uuid.into(),
        result: result.map(Into::into).map_err(Into::into),
    });
}

#[test]
fn episode_page_shows_details_and_notes() {
    let mut app = episodes_and_queue();
    press(&mut app, KeyCode::Down); // e3
    for close in [KeyCode::Char('i'), KeyCode::Esc] {
        press(&mut app, KeyCode::Char('i'));
        assert!(app.info.is_some() && requests(&mut app).is_empty());
        press(&mut app, close);
        assert!(app.info.is_none() && app.episode_screen.is_some());
    }
    // Fetched once.
    assert_eq!(std::mem::take(&mut app.pending_notes), ["e3"]);

    press(&mut app, KeyCode::Char('i'));
    let show = |app: &mut App| format!("{}", draw(app, 100, 24).backend());
    let screen = show(&mut app);
    for text in [
        "Episode e3",
        "Podcast 0",
        "2026-11-26 · 1h 00m · 40m left",
        "Enter plays this episode now",
        "Loading show notes",
    ] {
        assert!(screen.contains(text), "{text}: {screen}");
    }
    assert!(!screen.contains("in Up Next"), "{screen}");
    notes(&mut app, "e3", Err("offline"));
    assert!(show(&mut app).contains("offline"));
    press(&mut app, KeyCode::Char('r'));
    assert_eq!(app.pending_notes, ["e3"]);
    let long: String = (0..60).map(|i| format!("<p>Part {i}</p>")).collect();
    notes(&mut app, "e3", Ok(&long));
    let screen = show(&mut app);
    assert!(
        screen.contains("Part 3 ") && screen.contains("scroll · 0%"),
        "{screen}"
    );
    press(&mut app, KeyCode::End);
    let screen = show(&mut app);
    assert!(
        screen.contains("Part 59") && !screen.contains("Part 3 "),
        "{screen}"
    );

    // Its keys work on the episode itself.
    press(&mut app, KeyCode::Char('n'));
    press(&mut app, KeyCode::Home);
    assert!(show(&mut app).contains("Number 1 in Up Next"));
    press(&mut app, KeyCode::Char('a'));
    let screen = show(&mut app);
    assert!(
        screen.contains("archived") && screen.contains("a unarchive"),
        "{screen}"
    );
    assert_eq!(send_archives(&mut app).len(), 1);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.playing_uuid(), Some("e3"));
    assert!(matches!(
        requests(&mut app).as_slice(),
        [PlayerRequest::Play { start_at: 1200, .. }]
    ));
    let screen = show(&mut app);
    assert!(
        screen.contains("Playing now") && !screen.contains("Enter plays"),
        "{screen}"
    );

    for (w, h) in [(1, 1), (10, 5), (40, 10)] {
        draw(&mut app, w, h);
    }
    press(&mut app, KeyCode::Char('?'));
    let screen = show(&mut app);
    assert!(
        screen.contains("Play this episode now") && !screen.contains("scroll"),
        "{screen}"
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.info.is_some());
    press(&mut app, KeyCode::Char('u'));
    assert!(app.info.is_none() && app.up_next_screen.is_some());
}

#[test]
fn episode_page_stays_on_its_episode() {
    let mut app = library();
    server_queue(
        &mut app,
        vec![
            queued("now", "uuid-0"),
            queued("a", "uuid-1"),
            queued("b", "uuid-2"),
        ],
    );
    press(&mut app, KeyCode::Char('u'));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('i'));
    let screen = format!("{}", draw(&mut app, 100, 24).backend());
    assert!(
        screen.contains("Queued a") && screen.contains("Number 1"),
        "{screen}"
    );
    notes(&mut app, "a", Ok(""));
    let screen = format!("{}", draw(&mut app, 100, 24).backend());
    assert!(screen.contains("no show notes"), "{screen}");

    // The list changes underneath.
    server_queue(
        &mut app,
        vec![queued("now", "uuid-0"), queued("b", "uuid-2")],
    );
    app.up_next_changes.clear();
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.playing_uuid(), Some("a"));
    assert_eq!(changes(&mut app), [("now", "a".to_string())]);
}

#[test]
fn episode_page_shows_the_image() {
    let mut app = library();
    app.podcasts[0].art = fake_art(0);
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));
    press(&mut app, KeyCode::Char('i'));
    let title_at = |app: &mut App, width: u16| {
        let screen = format!("{}", draw(app, width, 30).backend());
        let line = screen.lines().find(|l| l.contains("Episode e1")).unwrap();
        line.chars().take_while(|&c| c != 'E').count()
    };
    // Next to the podcast's cover until it's here.
    let beside = title_at(&mut app, 120);
    assert!(beside > 20, "{beside}");
    assert!(!shows_episode_art(&mut app, 120));
    app.episode_art.apply(episode_art("e1"));
    assert!(shows_episode_art(&mut app, 120));
    assert_eq!(title_at(&mut app, 120), beside);
    // The text gets the room if there's little, or nothing to show.
    assert!(title_at(&mut app, 60) < 10);
    app.podcasts[0].art = Art::Failed;
    app.episode_art = EpisodeArt::new(true);
    assert!(title_at(&mut app, 120) < 10);

    // Turned off, nothing is fetched.
    let mut app = app.with_episode_images(false);
    app.podcasts[0].art = fake_art(0);
    assert!(title_at(&mut app, 120) < 10);
    assert_eq!(app.episode_art.missing(), None);
    press(&mut app, KeyCode::Esc);
    draw(&mut app, 120, 30);
    assert_eq!(app.episode_art.missing(), None);
    if std::env::var("SHOW").is_ok() {
        let mut app = app.with_episode_images(true);
        press(&mut app, KeyCode::Char('i'));
        println!("{}", draw(&mut app, 80, 24).backend());
    }
}
