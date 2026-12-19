//! The keyboard shortcuts.

use super::*;

#[test]
fn queue_keys_are_in_the_help_at_any_usual_width() {
    for width in [80, 100, 120, 200] {
        let mut app = episodes_and_queue();
        let screen = format!("{}", draw(&mut app, width, 24).backend());
        assert!(screen.contains("n next · e last · x unqueue"), "{screen}");
        assert!(screen.contains("? help"), "{screen}");
        press(&mut app, KeyCode::Char('u'));
        let screen = format!("{}", draw(&mut app, width, 24).backend());
        assert!(screen.contains("x remove"), "{screen}");
        assert!(screen.contains("? help"), "{screen}");
    }
}

#[test]
fn help_lists_the_keys_of_the_view() {
    let mut app = library();
    server_queue(&mut app, vec![queued("now", "uuid-0")]);
    // Opens the help, which fits a standard terminal, and closes it.
    let help = |app: &mut App| {
        press(app, KeyCode::Char('?'));
        let screen = format!("{}", draw(app, 80, 24).backend());
        assert!(screen.contains("Keyboard shortcuts"), "{screen}");
        assert!(screen.contains("Queued now"), "{screen}");
        assert!(!screen.contains("scroll"), "{screen}");
        assert!(screen.contains("Quit"), "{screen}");
        press(app, KeyCode::Char('?'));
        assert!(app.help.is_none());
        screen
    };
    let grid = help(&mut app);
    assert!(grid.contains("Open the podcast or folder") && grid.contains("Shift+← →"));
    assert!(!grid.contains("Go back") && !grid.contains("Archive"));

    press(&mut app, KeyCode::Enter);
    app.apply_episodes(loaded(0));
    let episodes = help(&mut app);
    assert!(episodes.contains("Show archived episodes") && episodes.contains("Go back"));
    assert!(!episodes.contains("Shift+"));
    press(&mut app, KeyCode::Char('A'));
    assert!(help(&mut app).contains("Hide archived episodes"));

    press(&mut app, KeyCode::Char('N'));
    assert!(help(&mut app).contains("Close New Releases"));
    press(&mut app, KeyCode::Char('u'));
    let up_next = help(&mut app);
    assert!(up_next.contains("Shift+↑ ↓ or K J") && up_next.contains("Close Up Next"));
    assert!(up_next.contains("Show New Releases"));
}

#[test]
fn keys_while_the_help_is_open() {
    let mut app = episodes_and_queue();
    press(&mut app, KeyCode::Char('?'));
    // The hidden view is left alone.
    for key in ['a', 'n', 'x', 'A'] {
        press(&mut app, KeyCode::Char(key));
    }
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    assert!(changes(&mut app).is_empty() && send_archives(&mut app).is_empty());
    assert!(requests(&mut app).is_empty());
    assert_eq!(app.episode_screen.as_ref().unwrap().selected, 0);
    // Playback keys still work.
    press(&mut app, KeyCode::Char(']'));
    assert_eq!(requests(&mut app).len(), 1);

    // It scrolls in a small window.
    let screen = format!("{}", draw(&mut app, 80, 12).backend());
    assert!(screen.contains("↑↓ scroll") && !screen.contains("Quit"));
    press(&mut app, KeyCode::End);
    let screen = format!("{}", draw(&mut app, 80, 12).backend());
    assert!(screen.contains("Quit"), "{screen}");
    for (w, h) in [(1, 1), (10, 3), (20, 5)] {
        draw(&mut app, w, h);
    }

    // Esc only closes the help; u goes straight to Up Next.
    press(&mut app, KeyCode::Esc);
    assert!(app.help.is_none() && app.episode_screen.is_some());
    press(&mut app, KeyCode::Char('?'));
    press(&mut app, KeyCode::Char('u'));
    assert!(app.help.is_none() && app.up_next.screen.is_some());
}
