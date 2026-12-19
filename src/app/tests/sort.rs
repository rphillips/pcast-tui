//! Sorting podcasts and episodes.

use super::*;

#[test]
fn sorts_the_grid() {
    let mut app = library();
    // Latest episodes: 0 none, 1 (in News) newest, 3, then 2 and 4.
    for (i, title, latest, added) in [
        (0, "The Zebra", "", "2024"),
        (1, "Beta", "2026-12-09", "2021"),
        (2, "alpha", "2026-12-01", "2022"),
        (3, "Mango", "2026-12-08", "2023"),
        (4, "Apple", "2026-11-01", "2025"),
    ] {
        let podcast = &mut app.podcasts[i].podcast;
        podcast.title = title.into();
        podcast.last_episode_published = Some(latest.into());
        podcast.date_added = Some(added.into());
    }
    app.folders[0].folder.date_added = Some("2020".into());
    let (p, news, empty) = (Item::Podcast, Item::Folder(0), Item::Folder(1));
    let position = [p(0), news, p(3), empty, p(4)];
    assert_eq!(app.items(), position);
    press(&mut app, KeyCode::Char('S')); // not for the user's own order
    assert_eq!(app.items(), position);
    press(&mut app, KeyCode::Right);

    press(&mut app, KeyCode::Char('s'));
    assert_eq!(app.items(), [p(4), empty, p(3), news, p(0)]);
    assert_eq!(app.selected_item(), Some(news));
    let screen = format!("{}", draw(&mut app, 120, 30).backend());
    assert!(screen.contains("5 subscriptions · name A–Z"), "{screen}");
    assert!(screen.contains("s sort"), "{screen}");

    // Changing it in a folder keeps the place in both grids.
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.items(), [p(2), p(1)]);
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(app.items(), [p(1), p(2)]);
    assert_eq!(app.selected_item(), Some(p(2)));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.items(), [news, p(3), p(4), p(0), empty]);
    assert_eq!(app.selected_item(), Some(news));
    // Those without an episode stay last.
    press(&mut app, KeyCode::Char('S'));
    assert_eq!(app.items(), [p(4), p(3), news, p(0), empty]);

    press(&mut app, KeyCode::Char('s'));
    assert_eq!(app.items(), [p(4), p(0), p(3), news, empty]);
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(app.items(), position);
}

#[test]
fn sorts_episodes() {
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    let mut list = loaded(0);
    let episodes = list.result.as_mut().unwrap();
    for (episode, (title, duration)) in episodes.iter_mut().zip([
        ("Banana", Some(100)),
        ("cherry", Some(300)),
        ("The Apple", None),
        ("Date", Some(200)),
    ]) {
        (episode.title, episode.duration) = (title.into(), duration);
    }
    app.apply_episodes(list);
    assert_eq!(visible_uuids(&app), ["e1", "e3"]);
    press(&mut app, KeyCode::Down); // e3
    press(&mut app, KeyCode::Char('A'));
    let selected = |app: &App| app.selected_episode().unwrap().uuid.clone();

    press(&mut app, KeyCode::Char('s'));
    assert_eq!(visible_uuids(&app), ["e4", "e3", "e2", "e1"]);
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(screen.contains("all episodes · oldest first"), "{screen}");
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(visible_uuids(&app), ["e2", "e4", "e1", "e3"]);
    assert_eq!(selected(&app), "e3");
    press(&mut app, KeyCode::Char('S'));
    assert_eq!(visible_uuids(&app), ["e1", "e4", "e2", "e3"]);
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(visible_uuids(&app), ["e3", "e1", "e2", "e4"]);
    assert_eq!(selected(&app), "e3");
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(screen.contains("all episodes · title A–Z"), "{screen}");

    // Hiding and archiving go by the order on screen.
    press(&mut app, KeyCode::Down); // e1
    press(&mut app, KeyCode::Char('A'));
    assert_eq!(visible_uuids(&app), ["e3", "e1"]);
    assert_eq!(selected(&app), "e1");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Char('a'));
    assert_eq!(visible_uuids(&app), ["e1"]);

    // Kept for this podcast, also when it's fetched again.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('A'));
    assert_eq!(visible_uuids(&app), ["e3", "e1", "e2", "e4"]);
    app.apply_episodes(loaded(0));
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(screen.contains("title A–Z"), "{screen}");
}

#[test]
fn episodes_start_in_the_order_saved_in_pocket_casts() {
    for (saved, first, label) in [
        (None, "e1", "newest first"),
        (Some(0), "e1", "title A–Z"),
        (Some(1), "e3", "title Z–A"),
        (Some(2), "e3", "oldest first"),
        (Some(3), "e1", "newest first"),
        (Some(4), "e1", "shortest first"),
        (Some(5), "e1", "longest first"),
        (Some(99), "e1", "newest first"),
    ] {
        let mut app = library();
        app.podcasts[0].podcast.episodes_sort_order = saved;
        // Fetched before it's opened.
        app.apply_episodes(loaded(0));
        press(&mut app, KeyCode::Enter);
        assert_eq!(visible_uuids(&app)[0], first, "{label}");
        let screen = format!("{}", draw(&mut app, 120, 24).backend());
        assert!(screen.contains(label), "{screen}");
    }
}

#[test]
fn sorts_new_releases() {
    let mut app = library();
    press(&mut app, KeyCode::Char('N'));
    press(&mut app, KeyCode::Char('s')); // nothing there yet
    press(&mut app, KeyCode::Char('s'));
    press(&mut app, KeyCode::Char('S'));
    let mut list = releases();
    list[0].episode.duration = Some(100);
    app.apply_new_releases(Ok(list.clone()));
    let uuids = |app: &App| {
        let list = app.new_releases_list();
        list.iter()
            .map(|r| r.episode.uuid.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(uuids(&app), ["r1", "r2"]); // shortest first
    press(&mut app, KeyCode::Char('S'));
    assert_eq!(uuids(&app), ["r2", "r1"]);
    assert_eq!(app.selected_release().unwrap().episode.uuid, "r1");
    press(&mut app, KeyCode::Char('s'));
    assert_eq!(uuids(&app), ["r1", "r2"]);
    let screen = format!("{}", draw(&mut app, 120, 24).backend());
    assert!(screen.contains("2 episodes · podcast A–Z"), "{screen}");
    app.apply_new_releases(Ok(list));
    press(&mut app, KeyCode::Char('S'));
    assert_eq!(uuids(&app), ["r2", "r1"]);
}
