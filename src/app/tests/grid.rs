//! The cover grid and folders.

use super::*;

fn flat(n: usize) -> App {
    let podcasts = (0..n).map(|i| podcast(i, "", i as i32)).collect();
    let mut app = App::new(podcasts, vec![], size());
    for (i, e) in app.podcasts.iter_mut().enumerate() {
        e.art = match i % 3 {
            0 => fake_art(i),
            1 => Art::Loading,
            _ => Art::Failed,
        };
    }
    app
}

#[test]
fn grid_layout_and_navigation() {
    let mut app = flat(10);
    draw(&mut app, 100, 40);
    // 100 cols / (22 + 1) = 4 tiles per row.
    assert_eq!(app.grid_cols, 4);

    press(&mut app, KeyCode::Down);
    assert_eq!(app.cursor.selected, 4);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.cursor.selected, 5);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.cursor.selected, 9);
    press(&mut app, KeyCode::Down); // no row below
    assert_eq!(app.cursor.selected, 9);
    press(&mut app, KeyCode::Char('g'));
    assert_eq!(app.cursor.selected, 0);
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(app.cursor.selected, 9);

    // Selection at the end scrolls the grid.
    draw(&mut app, 100, 20);
    assert!(app.cursor.scroll_row > 0);
    let row = app.cursor.selected / app.grid_cols;
    assert!(row < app.cursor.scroll_row + app.visible_rows);
}

#[test]
fn root_groups_podcasts_into_folders() {
    let app = library();
    assert_eq!(
        app.root,
        vec![
            Item::Podcast(0),
            Item::Folder(0),
            Item::Podcast(3),
            Item::Folder(1),
            Item::Podcast(4),
        ]
    );
    assert_eq!(
        app.folders[0].items,
        vec![Item::Podcast(2), Item::Podcast(1)]
    );
    assert!(app.folders[1].items.is_empty());

    // Root covers and the News collage load before covers inside folders;
    // the empty folder gets no job.
    let targets: Vec<Target> = app.artwork_jobs().iter().map(|j| j.target).collect();
    assert_eq!(
        targets,
        vec![
            Target::Podcast(0),
            Target::Folder(0),
            Target::Podcast(3),
            Target::Podcast(4),
            Target::Podcast(2),
            Target::Podcast(1),
        ]
    );
    assert_eq!(app.artwork_jobs()[1].uuids, vec!["uuid-2", "uuid-1"]);
}

#[test]
fn enter_and_leave_folder() {
    let mut app = library();
    let t = draw(&mut app, 120, 40);
    assert!(format!("{}", t.backend()).contains("▸ News"));

    // Enter on a podcast opens its episodes; Esc comes back.
    press(&mut app, KeyCode::Enter);
    assert!(app.open_folder.is_none());
    assert_eq!(app.episode_screen.as_ref().map(|s| s.podcast), Some(0));
    press(&mut app, KeyCode::Esc);
    assert!(app.episode_screen.is_none());

    press(&mut app, KeyCode::Right);
    assert_eq!(app.selected_item(), Some(Item::Folder(0)));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.open_folder.map(|(f, _)| f), Some(0));
    assert_eq!(app.items(), &[Item::Podcast(2), Item::Podcast(1)]);
    assert_eq!(app.cursor.selected, 0);

    let t = draw(&mut app, 120, 40);
    let screen = format!("{}", t.backend());
    assert!(screen.contains("› News"));
    assert!(screen.contains("Podcast 2"));
    assert!(!screen.contains("Podcast 0"));

    // Movement is bounded by the folder's contents.
    press(&mut app, KeyCode::Char('G'));
    assert_eq!(app.cursor.selected, 1);

    // Esc returns to the root with the folder still selected.
    press(&mut app, KeyCode::Esc);
    assert!(app.open_folder.is_none());
    assert_eq!(app.selected_item(), Some(Item::Folder(0)));

    // Esc at the root doesn't quit.
    press(&mut app, KeyCode::Esc);
    assert!(app.running);
}

#[test]
fn empty_folder_and_empty_library() {
    let mut app = library();
    app.cursor.selected = 3; // "Empty" folder
    press(&mut app, KeyCode::Enter);
    let t = draw(&mut app, 120, 30);
    assert!(format!("{}", t.backend()).contains("This folder is empty"));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.cursor.selected, 0);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.cursor.selected, 3);

    let mut app = flat(0);
    draw(&mut app, 80, 20);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.cursor.selected, 0);
    assert!(app.open_folder.is_none());
}

#[test]
fn artwork_results_fill_slots() {
    let mut app = library();
    app.apply_artwork(Loaded {
        target: Target::Folder(0),
        result: Err(anyhow::anyhow!("nope")),
    });
    assert!(matches!(app.folders[0].art, Art::Failed));
    assert_eq!(app.art_loaded, 1);
    // Out-of-range targets are ignored.
    app.apply_artwork(Loaded {
        target: Target::Podcast(99),
        result: Err(anyhow::anyhow!("nope")),
    });
    assert_eq!(app.art_loaded, 1);
}

#[test]
fn new_episodes_are_marked() {
    fn set(app: &mut App, i: usize, status: Option<i32>, archived: Option<bool>) -> bool {
        let podcast = &mut app.podcasts[i].podcast;
        podcast.last_episode_uuid = Some("e1".into());
        podcast.last_episode_playing_status = status;
        podcast.last_episode_archived = archived;
        app.has_new_episode(Item::Podcast(i))
    }
    let mut app = library();
    let (news, empty) = (Item::Folder(0), Item::Folder(1));
    assert!(!app.has_new_episode(Item::Podcast(0))); // nothing known
    assert!(!set(&mut app, 1, None, None));
    assert!(!set(&mut app, 1, Some(2), Some(false))); // started
    assert!(!set(&mut app, 1, Some(3), Some(false))); // played
    assert!(!set(&mut app, 1, Some(1), Some(true))); // archived
    assert!(!app.has_new_episode(news));
    assert!(set(&mut app, 1, Some(0), Some(false)));
    assert!(set(&mut app, 1, Some(1), None));
    assert!(app.has_new_episode(news) && !app.has_new_episode(empty));

    // On the title until there's a cover.
    assert!(set(&mut app, 0, Some(1), Some(false)));
    let screen = format!("{}", draw(&mut app, 120, 30).backend());
    assert!(screen.contains("┃● Podcast 0"), "{screen}");
    assert!(screen.contains("● ▸ News"), "{screen}");
    assert!(!screen.contains("● ▸ Empty"), "{screen}");
    app.podcasts[0].art = fake_art(0);
    let badged = draw(&mut app, 120, 30).backend().buffer().clone();
    assert!(!set(&mut app, 0, Some(3), Some(false)));
    let plain = draw(&mut app, 120, 30).backend().buffer().clone();
    let changed = badged.diff(&plain);
    // Only the top right corner of the first tile, which starts at 3, 1.
    assert!(!changed.is_empty());
    let changed: Vec<(u16, u16)> = changed.iter().map(|c| (c.0, c.1)).collect();
    assert!(
        changed
            .iter()
            .all(|(x, y)| (19..24).contains(x) && (2..5).contains(y)),
        "{changed:?}"
    );

    // Nor anywhere if they're turned off.
    assert!(set(&mut app, 0, Some(1), Some(false)));
    let mut app = app.with_badges(false);
    assert_eq!(*draw(&mut app, 120, 30).backend().buffer(), {
        set(&mut app, 0, Some(3), Some(false));
        set(&mut app, 1, Some(3), Some(false));
        draw(&mut app, 120, 30).backend().buffer().clone()
    });
    assert!(!format!("{}", draw(&mut app, 120, 30).backend()).contains('●'));

    // The key turns them back on, and off again, in folders too.
    set(&mut app, 0, Some(1), Some(false));
    set(&mut app, 2, Some(1), Some(false));
    let toggle = |app: &mut App| {
        press(app, KeyCode::Char('*'));
        format!("{}", draw(app, 120, 30).backend())
    };
    assert!(toggle(&mut app).contains("● ▸ News"));
    assert!(!toggle(&mut app).contains('●'));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(toggle(&mut app).contains("● Podcast 2"));
}

#[test]
fn new_episode_marks_follow_what_happens() {
    let is_new = |app: &App| app.has_new_episode(Item::Podcast(0));
    // Fetching the episodes finds a new one; playing it ends that.
    let mut app = library();
    server_queue(&mut app, vec![]);
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));
    assert!(is_new(&app));
    press(&mut app, KeyCode::Enter);
    app.apply_player_event(PlayerEvent::FileLoaded);
    assert!(is_new(&app));
    app.apply_player_event(PlayerEvent::Position(1));
    app.save_progress();
    assert!(!is_new(&app));

    // So does archiving it, unless that fails.
    let mut app = library();
    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('a')); // not the latest
    assert!(is_new(&app));
    press(&mut app, KeyCode::Char('a'));
    assert!(!is_new(&app));
    send_archives(&mut app);
    app.apply_archive_result(Ok(()));
    app.apply_archive_result(Err("offline".into()));
    assert!(is_new(&app));

    // New Releases tell too, but older episodes there don't count.
    let mut app = library();
    let latest = &mut app.podcasts[2].podcast;
    latest.last_episode_uuid = Some("latest".into());
    latest.last_episode_published = Some("2026-12-18T00:00:00Z".into());
    latest.last_episode_playing_status = Some(3);
    app.apply_new_releases(Ok(releases()));
    assert!(app.has_new_episode(Item::Podcast(1)));
    assert!(!app.has_new_episode(Item::Podcast(2)));
}
