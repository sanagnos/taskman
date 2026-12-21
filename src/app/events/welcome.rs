use super::*;
use crate::app::{ASK_ARMS, welcome::Found};
use crate::store::{Cli, Layout};
use crossterm::event::{KeyEvent, KeyEventKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A home folder of the test's own, resolved.
fn home() -> PathBuf {
    let dir = store::scratch::dir().join("home");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(dir).unwrap()
}

/// The first run's app, its welcome screen drawn a moment ago, `found` installed.
fn fresh(found: Option<Cli>) -> App {
    let mut app = offline(Saved::default());
    app.welcome.find = Arc::new(move || found);
    app.welcome.home = Some(home());
    draw(&mut app, 80, 24);
    app
}

/// The same, in view long enough for Enter to count, and the lookup answered.
fn waiting() -> App {
    let mut app = fresh(Some(Cli::Claude));
    app.welcome_looks();
    settle(&mut app);
    assert_eq!(app.welcome.found, Found::Cli(Cli::Claude));
    app.welcome.arm();
    app
}

fn enter(app: &mut App) {
    app.on_key(key(KeyCode::Enter));
}

fn nothing_added(app: &App) -> bool {
    app.projects.is_empty() && app.tickets.is_empty()
}

fn files(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn enter_starts_an_agent_in_the_home_folder() {
    for layout in [Layout::Sidebar, Layout::Tiles] {
        let mut app = waiting();
        app.config.layout = layout;
        enter(&mut app);
        assert_eq!(app.projects.len(), 1);
        assert_eq!((app.projects[0].name.as_str(), &app.projects[0].repo), ("home", &home()));
        let t = &app.tickets[app.sel].t;
        assert_eq!((t.key.as_str(), t.agent.as_deref()), ("home-main", Some("main")));
        assert_eq!((t.cli, &t.cwd, t.sandboxed), (Cli::Claude, &home(), false));
        // The user lands in it, with no form in the way, and it starts as any session does.
        assert!(matches!(app.mode, Mode::Normal) && app.shown(app.sel), "{layout:?}");
        assert_eq!((saved().projects.len(), saved().tickets.len()), (1, 1));
        assert_eq!(files(&home()), 0, "taskman wrote to the home folder");
    }
}

/// Without the key nothing is added, however long the screen shows, and no other key does it.
#[test]
fn only_a_plain_enter_adds_anything() {
    let mut app = waiting();
    for event in [
        KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat),
        KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release),
        key(KeyCode::Char(' ')),
        key(KeyCode::Esc),
    ] {
        app.welcome.arm();
        app.on_key(event);
        assert!(nothing_added(&app), "{event:?}");
    }
    app.welcome.arm();
    app.on_paste("claude\n");
    assert!(nothing_added(&app));
    // After the prefix, it's no command.
    app.welcome.arm();
    prefix(&mut app, KeyCode::Enter);
    assert!(nothing_added(&app));
}

#[test]
fn an_enter_meant_for_something_else_adds_nothing() {
    // Typed ahead, before the screen has been drawn, and as it has just come up.
    let mut app = offline(Saved::default());
    app.welcome.home = Some(home());
    app.welcome.found = Found::Cli(Cli::Claude);
    enter(&mut app);
    draw(&mut app, 80, 24);
    enter(&mut app);
    assert!(nothing_added(&app));
    assert_eq!(toast(&app), Some("Press Enter again to start: that one came too soon"));
    // Held down, or part of a paste that comes as keys: each key starts the wait again.
    let mut app = waiting();
    app.on_key(key(KeyCode::Char('x')));
    for _ in 0..20 {
        enter(&mut app);
    }
    assert!(nothing_added(&app));

    // Right after a dialog closes, though the screen was there before it.
    let mut app = waiting();
    prefix(&mut app, KeyCode::Char('P'));
    assert!(matches!(app.mode, Mode::Settings(_)));
    draw(&mut app, 80, 24);
    app.on_key(key(KeyCode::Esc));
    app.on_key(key(KeyCode::Esc));
    assert!(matches!(app.mode, Mode::Normal));
    enter(&mut app);
    draw(&mut app, 80, 24);
    enter(&mut app);
    assert!(nothing_added(&app));
    // Once it's been quiet, Enter is for the screen again.
    app.welcome.arm();
    enter(&mut app);
    assert_eq!(app.projects.len(), 1);
}

/// What's typed, pasted, wheeled or clicked on the heels of the Enter stays out of the session,
/// whose first question may be whether to trust the folder.
#[test]
fn nothing_after_the_enter_reaches_the_session_at_once() {
    let mut app = waiting();
    // A drag across the welcome screen, still held.
    let c = app.areas.claude;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), c.x, c.y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), c.x + 5, c.y);
    enter(&mut app);
    assert!(app.selection.is_none());
    // A CLI that asked for the mouse, so the wheel would be typed into it.
    let to_session =
        attach(&mut app, "home-main", "\x1b[?1000h\x1b[?1006h> Yes, I trust this folder");
    let hits = |app: &mut App| {
        enter(app);
        app.on_paste("y\n");
        for kind in [
            MouseEventKind::ScrollUp,
            MouseEventKind::ScrollDown,
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            mouse(app, kind, c.x + 5, c.y);
        }
    };
    hits(&mut app);
    draw(&mut app, 80, 24);
    hits(&mut app);
    assert_eq!(sent(&to_session), "");
    assert_eq!((app.projects.len(), app.tickets.len()), (1, 1), "added twice");
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(selected(&app), "home-main");
    // Longer than a held key takes to repeat, which is most of a second on some desktops.
    assert!(app.tiles.hold.ends_in().unwrap() > Duration::from_millis(1000));
    assert_eq!(ASK_ARMS, Duration::from_millis(1500));
    app.tiles.hold.end_at(Instant::now());
    enter(&mut app);
    assert_eq!(sent(&to_session), "\r");
}

#[test]
fn enter_waits_for_the_lookup() {
    let mut app = fresh(Some(Cli::Codex));
    app.welcome.arm();
    app.welcome_looks();
    // Pressed twice, it's one ask.
    enter(&mut app);
    enter(&mut app);
    assert!(nothing_added(&app) && app.toast.is_none());
    settle(&mut app);
    assert_eq!((app.projects.len(), app.tickets.len()), (1, 1));
    assert_eq!(app.tickets[app.sel].t.cli, Cli::Codex);

    // Something else came up meanwhile: the Enter is taken back.
    let mut app = fresh(Some(Cli::Claude));
    app.welcome.arm();
    enter(&mut app);
    prefix(&mut app, KeyCode::Char('P'));
    settle(&mut app);
    app.on_key(key(KeyCode::Esc));
    assert!(nothing_added(&app));

    // The lookup hit a bug: Claude, whose pane says what's wrong if anything is.
    let mut app = fresh(None);
    panicking(&mut app);
    app.welcome_looks();
    settle_until(&mut app, |app| app.welcome.found != Found::Unknown);
    assert_eq!(app.welcome.found, Found::Cli(Cli::Claude));
}

#[test]
fn with_no_cli_enter_looks_again() {
    let mut app = fresh(None);
    app.welcome_looks();
    settle(&mut app);
    assert_eq!(app.welcome.found, Found::Missing);
    // Asked for once, not at each tick.
    app.welcome_looks();
    app.welcome.arm();
    enter(&mut app);
    settle(&mut app);
    assert!(nothing_added(&app));
    assert!(toast(&app).unwrap().contains("install one, then press Enter"), "{:?}", toast(&app));
    // Installed since.
    app.welcome.find = Arc::new(|| Some(Cli::Codex));
    app.welcome.arm();
    enter(&mut app);
    settle(&mut app);
    assert_eq!(app.tickets[app.sel].t.cli, Cli::Codex);
}

/// Home as a repository's main checkout is a project as any is; inside another repository, or as
/// a worktree of one, it would open a folder the key doesn't name.
#[test]
fn a_home_folder_in_a_repository() {
    let git = |dir: &Path, args: &[&str]| {
        let mut cmd = crate::clone::tests::isolated_git();
        cmd.current_dir(dir).env("HOME", store::scratch::dir()).args(args);
        assert!(cmd.output().unwrap().status.success(), "git {args:?}");
    };
    let refused = |app: &mut App, why: &str| {
        app.welcome.arm();
        enter(app);
        assert!(nothing_added(app), "{why}");
        let said = toast(app).unwrap_or_default().to_string();
        assert!(said.contains(why) && said.ends_with("ctrl+a P adds another folder"), "{said}");
        assert!(matches!(app.mode, Mode::Normal));
    };
    let mut app = waiting();
    let outer = home();
    git(&outer, &["init", "-q", "-b", "main"]);
    let inner = outer.join("dana");
    std::fs::create_dir(&inner).unwrap();
    app.welcome.home = Some(inner);
    refused(&mut app, "is part of the repository at");
    git(
        &outer,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "one",
        ],
    );
    let linked = store::scratch::dir().join("linked");
    git(&outer, &["worktree", "add", "-q", linked.to_str().unwrap()]);
    app.welcome.home = Some(linked);
    refused(&mut app, "is part of the repository at");
    app.welcome.home = Some(outer.join("gone"));
    refused(&mut app, "isn't there");
    app.welcome.home = None;
    refused(&mut app, "HOME isn't set");
    // A sandboxed session's clone kept in it.
    app.welcome.home = Some(outer.clone());
    let mut clone = crate::clone::tests::record(crate::clone::Stage::Ready);
    (clone.path, clone.real) = (outer.join("acme-ENG-52"), outer.join("acme-ENG-52"));
    crate::clone::hand_over(&[clone]);
    refused(&mut app, "sandboxed session's own clone");
    crate::clone::hand_over(&[]);

    app.welcome.arm();
    enter(&mut app);
    assert_eq!(app.projects[0].repo, outer);
}
