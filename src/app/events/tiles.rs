//! The Tiles layout (`tiles.rs`): switching to it and back, zooming in and out by key and mouse,
//! what reaches a session at each level, and what's seen.

use super::*;
use crate::app::tiles::Zoom;
use crate::store::Layout;

/// `acme_app` in the Tiles layout, laid out at 160 by 40, on every project.
fn tiled() -> App {
    let mut app = acme_app();
    app.set_layout(Layout::Tiles);
    draw(&mut app, 160, 40);
    app
}

/// Moves the cursor right to session `i`'s card, in a few steps at most: a cursor that can't
/// get there fails the test rather than hang it.
fn cursor_to(app: &mut App, i: usize) {
    for _ in 0..12 {
        if app.tile_card() == Some(i) {
            return;
        }
        app.on_key(key(KeyCode::Right));
    }
    panic!("the cursor never reached card {i}: at {:?}", app.tile_card());
}

/// The session just opened is past its hold (`App::tiles_holds_key`): drawn, and quiet long
/// enough, so keys go to it.
fn armed(app: &mut App) {
    draw(app, 160, 40);
    app.tiles.hold.end_at(std::time::Instant::now());
}

/// The middle of the tile or card drawn for `hit`.
fn click_on(app: &mut App, hit: Hit) {
    let (r, _) = *app.tiles.hits.iter().find(|(_, h)| *h == hit).expect("not drawn");
    mouse(app, MouseEventKind::Down(MouseButton::Left), r.x + r.width / 2, r.y + 1);
    mouse(app, MouseEventKind::Up(MouseButton::Left), r.x + r.width / 2, r.y + 1);
}

#[test]
fn prefix_l_switches_to_tiles_and_back_and_saves_the_layout() {
    let mut app = acme_app();
    draw(&mut app, 160, 40);
    prefix(&mut app, KeyCode::Char('L'));
    assert_eq!(app.zoom(), Some(Zoom::All));
    assert!(matches!(app.mode, Mode::Normal), "not the notices, which `L` once opened");
    assert!(config_file().contains(r#""layout": "tiles""#), "{}", config_file());
    // On the selected session's project.
    assert_eq!(app.tile_project(), Some(0));
    assert!(draw(&mut app, 160, 40).contains("Tiles · All projects"));
    prefix(&mut app, KeyCode::Char('L'));
    assert_eq!(app.zoom(), None);
    assert!(config_file().contains(r#""layout": "sidebar""#), "{}", config_file());
    assert!(!draw(&mut app, 160, 40).contains("All projects"));
}

/// A config that says Tiles opens on every project, the cursor on the selected session's.
#[test]
fn the_layout_saved_is_the_one_taskman_opens_with() {
    let mut saved = crate::app::test_support::acme();
    saved.selected = 6; // notes-writer, in notes
    let config = store::Config { layout: Layout::Tiles, ..Default::default() };
    let app = App::from_saved(
        std::path::Path::new("/opt/taskman"),
        saved,
        config,
        crate::update::Updater::disabled(),
        Default::default(),
    );
    assert_eq!(app.zoom(), Some(Zoom::All));
    assert_eq!(app.tile_project(), Some(1));
    assert!(app.session_hidden() && !app.shown(app.sel));
}

#[test]
fn settings_picks_the_layout() {
    let mut app = acme_app();
    draw(&mut app, 160, 40);
    app.open_settings(crate::app::SettingsItem::General, false);
    app.on_key(key(KeyCode::Enter));
    choose(&mut app, "Layout", "Tiles");
    submit(&mut app);
    assert_eq!(app.config.layout, Layout::Tiles);
    assert!(config_file().contains(r#""layout": "tiles""#), "{}", config_file());
    app.mode = Mode::Normal;
    assert_eq!(app.zoom(), Some(Zoom::All));
}

/// On the tiles and the cards, keys move the cursor and zoom: none reaches a session, and moving
/// selects nothing.
#[test]
fn keys_on_the_tiles_move_and_zoom_and_reach_no_session() {
    let mut app = tiled();
    let to_session = attach(&mut app, "ENG-52", SCREEN);
    for c in ['y', 'x', 'q'] {
        app.on_key(key(KeyCode::Char(c)));
    }
    app.on_paste("pasted");
    app.on_key(key(KeyCode::Right));
    assert_eq!(app.tile_project(), Some(1));
    app.on_key(key(KeyCode::Left));
    app.on_key(key(KeyCode::Enter));
    assert_eq!(app.zoom(), Some(Zoom::Project));
    // On the selected session's card: lead, the reviewer, then ENG-52.
    assert_eq!(app.tile_card(), Some(index(&app, "ENG-52")));
    app.on_key(key(KeyCode::Right));
    assert_eq!(app.tile_card(), Some(index(&app, "ENG-53")));
    app.on_key(key(KeyCode::Up));
    assert_eq!(selected(&app), "ENG-52", "the cursor selects nothing");
    app.on_key(key(KeyCode::Esc));
    assert_eq!(app.zoom(), Some(Zoom::All));
    assert_eq!(sent(&to_session), "");
    assert!(matches!(app.mode, Mode::Normal));
}

/// Enter on a card opens its session, where every key goes to it, Esc included; `prefix Esc`
/// zooms out to its project, the cursor on its card.
#[test]
fn enter_opens_a_session_where_every_key_goes_to_it() {
    let mut app = tiled();
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Right));
    app.on_key(key(KeyCode::Enter));
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "ENG-53"));
    let to_session = attach(&mut app, "ENG-53", SCREEN);
    armed(&mut app);
    app.on_key(key(KeyCode::Char('y')));
    app.on_key(key(KeyCode::Esc));
    assert_eq!(sent(&to_session), "y\x1b");
    assert_eq!(app.zoom(), Some(Zoom::Session));
    prefix(&mut app, KeyCode::Esc);
    assert_eq!(app.zoom(), Some(Zoom::Project));
    assert_eq!(app.tile_card(), Some(index(&app, "ENG-53")));
    // In the sidebar layout, `prefix Esc` only cancels.
    app.set_layout(Layout::Sidebar);
    prefix(&mut app, KeyCode::Esc);
    assert_eq!((app.zoom(), selected(&app)), (None, "ENG-53"));
}

/// The session's pane at the session level is the sidebar layout's with the sidebar's room
/// added; zoomed out, the pane keeps that size, so zooming in and out never resizes it.
#[test]
fn zooming_keeps_the_sessions_size() {
    let mut app = tiled();
    let session = app.areas.claude;
    app.on_key(key(KeyCode::Enter));
    lay_out(&mut app, 160, 40);
    assert_eq!(app.areas.claude, session);
    app.on_key(key(KeyCode::Enter));
    lay_out(&mut app, 160, 40);
    assert_eq!(app.areas.claude, session);
    assert!(app.areas.tiles.is_none());
    app.set_layout(Layout::Sidebar);
    lay_out(&mut app, 160, 40);
    assert_eq!(app.areas.claude.height, session.height);
    assert_eq!(app.areas.claude.width + 30, session.width, "the sidebar's 30 columns");
}

/// `prefix prefix` from the tiles lands in the session that needs you, shown.
#[test]
fn prefix_prefix_on_the_tiles_opens_what_needs_you() {
    let mut app = tiled();
    app.on_key(ctrl('a'));
    app.on_key(ctrl('a'));
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "ENG-53"));
    // From the cards too.
    prefix(&mut app, KeyCode::Esc);
    assert_eq!(app.zoom(), Some(Zoom::Project));
    app.on_key(ctrl('a'));
    app.on_key(ctrl('a'));
    assert_eq!(app.zoom(), Some(Zoom::Session));
    // And find's pick.
    prefix(&mut app, KeyCode::Esc);
    prefix(&mut app, KeyCode::Char('/'));
    assert!(app.find_picker(), "Tiles has no sidebar to narrow");
    for c in "ENG-61".chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
    app.on_key(key(KeyCode::Enter));
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "ENG-61"));
}

/// On the tiles the selected session is out of sight: what it does is news, it counts among
/// those waiting, and a new wait rings the bell.
#[test]
fn the_selected_session_out_of_sight_on_the_tiles_is_news() {
    let mut app = tiled();
    let eng52 = index(&app, "ENG-52");
    assert!(!app.shown(eng52));
    app.tickets[eng52].status.state = AgentState::Needs;
    // ENG-53 and notes-writer need you, acme-lead and ENG-70 finished; ENG-52 counts now too.
    assert_eq!(app.wanting(), (3, 2));
    app.started_waiting(eng52);
    assert!(app.bell);
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    assert!(app.shown(eng52));
    assert_eq!(app.wanting(), (2, 2));
}

/// A finished turn of the selected session's, reported while the tiles show, is news even if
/// what came before was seen; in the session, or in the sidebar layout, it isn't.
#[test]
fn a_turn_ending_on_the_tiles_stays_unseen() {
    // Each turn's record is a later one, as a hook's would be.
    let ends_turn = |app: &mut App, ts: i64| {
        let i = index(app, "ENG-52");
        app.tickets[i].status.state = AgentState::Working;
        app.tickets[i].status.seen = true;
        let rec = crate::hook::status_record(
            crate::status_file::HookState::Done,
            Some("sid-52"),
            None,
            "",
            ts,
        );
        let path = store::status_file("/src/acme".as_ref(), "ENG-52");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, rec.to_string()).unwrap();
        app.tickets[i].status.mtime = None;
        app.poll_status();
        let status = &app.tickets[i].status;
        (status.state, status.seen)
    };
    let mut app = tiled();
    attach(&mut app, "ENG-52", SCREEN);
    assert_eq!(ends_turn(&mut app, 1), (AgentState::Done, false));
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    assert_eq!(ends_turn(&mut app, 2), (AgentState::Done, true));
    app.set_layout(Layout::Sidebar);
    assert_eq!(ends_turn(&mut app, 3), (AgentState::Done, true));
}

/// What acts on one session waits for one to be shown; the sidebar's own keys say there's none.
#[test]
fn commands_for_one_session_wait_for_one_on_the_tiles() {
    let mut app = tiled();
    prefix(&mut app, KeyCode::Char('x'));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(toast(&app), Some("That's for one session: open one with Enter first"));
    prefix(&mut app, KeyCode::Char('b'));
    assert_eq!(toast(&app), Some("That's for the sidebar, which Tiles hides: ctrl+a L shows it"));
    assert!(!app.prefs.sidebar_collapsed);
    // Adding goes to the project under the cursor.
    app.on_key(key(KeyCode::Right));
    assert_eq!(app.current_project(), Some(1));
    // In a session, they work.
    app.on_key(key(KeyCode::Left));
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    prefix(&mut app, KeyCode::Char('x'));
    assert!(matches!(app.mode, Mode::ConfirmClose));
}

/// Closing the session shown goes back to its project's cards, not to whichever session is
/// selected in its place.
#[test]
fn closing_the_session_shown_goes_back_to_its_project() {
    let mut app = tiled();
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Home));
    app.on_key(key(KeyCode::Enter));
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "acme-lead"));
    prefix(&mut app, KeyCode::Char('x'));
    app.on_key(key(KeyCode::Enter));
    assert!(!app.tickets.iter().any(|tv| tv.t.key == "acme-lead"));
    assert_eq!((app.zoom(), app.tile_project()), (Some(Zoom::Project), Some(0)));
}

/// A click moves the cursor to a tile; a second on it zooms in, even where the cursor already
/// was. The breadcrumb's levels zoom out to them.
#[test]
fn a_click_points_and_a_second_zooms_in() {
    let mut app = tiled();
    click_on(&mut app, Hit::Project(1));
    assert_eq!((app.zoom(), app.tile_project()), (Some(Zoom::All), Some(1)));
    click_on(&mut app, Hit::Project(1));
    assert_eq!(app.zoom(), Some(Zoom::Project));
    draw(&mut app, 160, 40);
    // The only card, under the cursor already: one click only points at it.
    let writer = index(&app, "notes-writer");
    assert_eq!(app.tile_card(), Some(writer));
    let hint = "Click again or Enter to open";
    assert!(!footer(&mut app).contains(hint), "{}", footer(&mut app));
    click_on(&mut app, Hit::Ticket(writer));
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Project), "ENG-52"));
    // The footer says what a second click does, however long it takes to come.
    assert!(footer(&mut app).contains(hint), "{}", footer(&mut app));
    click_on(&mut app, Hit::Ticket(writer));
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "notes-writer"));
    draw(&mut app, 160, 40);
    let (all, _) = app.tiles.crumbs[0];
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), all.x, all.y);
    assert_eq!((app.zoom(), app.tile_project()), (Some(Zoom::All), Some(1)));
}

/// The footer's row, drawn at 160 by 40.
fn footer(app: &mut App) -> String {
    let screen = draw(app, 160, 40);
    screen
        .lines()
        .rev()
        .find(|l| !l.trim_matches(|c| c == '"' || c == ' ').is_empty())
        .unwrap_or_default()
        .to_string()
}

/// Opening a session on the tiles leaves the sidebar's folds as they were: the tiles show none,
/// so unfolding its project would undo a fold the user can't see.
#[test]
fn opening_a_session_on_the_tiles_keeps_the_sidebars_folds() {
    let mut app = acme_app();
    assert!(app.projects[1].collapsed, "notes starts folded");
    app.set_layout(Layout::Tiles);
    draw(&mut app, 160, 40);
    app.on_key(key(KeyCode::Right));
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "notes-writer"));
    prefix(&mut app, KeyCode::Char('L'));
    assert!(app.projects[1].collapsed, "the fold was undone");
    assert!(saved().projects[1].collapsed, "the fold was saved undone");
}

/// The wheel scrolls the tiles a row at a time; a key that moves the cursor brings it back
/// into view.
#[test]
fn the_wheel_scrolls_the_tiles() {
    let mut app = crate::app::test_support::many_projects(12);
    app.set_layout(Layout::Tiles);
    draw(&mut app, 80, 24);
    assert_eq!(app.tiles.cols, 2);
    mouse(&mut app, MouseEventKind::ScrollDown, 40, 10);
    draw(&mut app, 80, 24);
    assert_eq!(app.tiles.top, 1);
    assert!(!app.tiles.hits.iter().any(|(_, h)| *h == Hit::Project(0)));
    app.on_key(key(KeyCode::Right));
    draw(&mut app, 80, 24);
    assert_eq!(app.tiles.top, 0, "the cursor's row comes back into view");
    for _ in 0..12 {
        app.on_key(key(KeyCode::Down));
    }
    draw(&mut app, 80, 24);
    assert_eq!(app.tile_project(), Some(11));
    assert!(app.tiles.hits.iter().any(|(_, h)| *h == Hit::Project(11)));
}

/// With nothing added yet, the tiles take the keys that add something without the prefix.
#[test]
fn with_nothing_added_the_tiles_take_the_keys_that_add() {
    let mut app = offline(Saved::default());
    app.set_layout(Layout::Tiles);
    draw(&mut app, 80, 24);
    assert_eq!(app.zoom(), Some(Zoom::All));
    app.on_key(key(KeyCode::Char('P')));
    assert!(matches!(app.mode, Mode::Settings(_)));
}

/// In a session on the tiles, a click where the sidebar's cards were before the switch is the
/// session's: it selects no other card and starts no drag.
#[test]
fn a_click_where_the_sidebar_was_stays_in_the_session() {
    let mut app = acme_app();
    draw(&mut app, 160, 40);
    let (card, _) =
        *app.sidebar_hits.iter().find(|(_, h)| *h == Hit::Ticket(index(&app, "ENG-61"))).unwrap();
    prefix(&mut app, KeyCode::Char('L'));
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    draw(&mut app, 160, 40);
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "ENG-52"));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), card.x + 2, card.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), card.x + 2, card.y);
    assert_eq!(selected(&app), "ENG-52");
    assert!(app.drag.is_none());
}

/// `prefix Esc` zooms out of a session only: on the cards it cancels, as elsewhere.
#[test]
fn prefix_esc_on_the_cards_cancels() {
    let mut app = tiled();
    app.on_key(key(KeyCode::Enter));
    prefix(&mut app, KeyCode::Esc);
    assert_eq!(app.zoom(), Some(Zoom::Project));
}

/// Tiles shows every project, so `prefix ]` goes through one folded in the sidebar too.
#[test]
fn next_and_previous_reach_projects_folded_in_the_sidebar() {
    let mut app = tiled();
    for p in &mut app.projects {
        p.collapsed = true;
    }
    prefix(&mut app, KeyCode::Char(']'));
    assert_ne!(selected(&app), "ENG-52");
    assert_eq!(app.zoom(), Some(Zoom::Session));
}

/// Deleting the project of the session shown goes out to every project, not into whichever
/// session is selected in its place.
#[test]
fn deleting_the_shown_sessions_project_goes_out_to_every_project() {
    let mut app = tiled();
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    assert_eq!(app.zoom(), Some(Zoom::Session));
    app.delete_project(0);
    assert_eq!(app.zoom(), Some(Zoom::All));
    assert!(!app.shown(app.sel));
}

/// The cursor stays on its card when one is added before it, and on its project when one
/// before it goes.
#[test]
fn the_cursor_stays_on_what_it_was_on() {
    let mut app = tiled();
    app.on_key(key(KeyCode::Enter));
    let eng_61 = index(&app, "ENG-61");
    cursor_to(&mut app, eng_61);
    // An agent comes in, as `taskman add` adds one: before every ticket among the cards.
    let helper = crate::app::test_support::agent("helper", crate::store::Cli::Claude, None);
    app.tickets.push(crate::app::TicketView::new(helper));
    draw(&mut app, 160, 40);
    assert_eq!(app.tile_card(), Some(index(&app, "ENG-61")));

    // A card closed before it, as `taskman close` closes one.
    let lead = index(&app, "acme-lead");
    app.tickets.remove(lead);
    app.sel = index(&app, "ENG-52");
    draw(&mut app, 160, 40);
    assert_eq!(app.tile_card(), Some(index(&app, "ENG-61")));

    // A project before it deleted, with a third after it so its place would name another.
    let mut app = crate::app::test_support::many_projects(3);
    app.set_layout(Layout::Tiles);
    draw(&mut app, 160, 40);
    app.on_key(key(KeyCode::End));
    assert_eq!(app.projects[app.tile_project().unwrap()].name, "acme-02");
    let before = app.tile_project();
    app.on_key(key(KeyCode::Left));
    app.on_key(key(KeyCode::Right));
    assert_eq!(app.tile_project(), before);
    app.on_key(key(KeyCode::Left));
    app.delete_project(0);
    draw(&mut app, 160, 40);
    assert_eq!(app.projects[app.tile_project().unwrap()].name, "notes");
}

/// A click remembered by place opens nothing once the cards have moved: the card now in that
/// place takes a click of its own first.
#[test]
fn a_click_before_the_cards_moved_only_points() {
    let mut app = tiled();
    app.on_key(key(KeyCode::Enter));
    draw(&mut app, 160, 40);
    let eng_61 = index(&app, "ENG-61");
    click_on(&mut app, Hit::Ticket(eng_61));
    let lead = index(&app, "acme-lead");
    app.tickets.remove(lead);
    app.sel = index(&app, "ENG-52");
    draw(&mut app, 160, 40);
    // ENG-70 is where ENG-61 was among the tickets.
    let eng_70 = index(&app, "ENG-70");
    assert_eq!(eng_70, eng_61);
    click_on(&mut app, Hit::Ticket(eng_70));
    assert_eq!(app.zoom(), Some(Zoom::Project), "one click on ENG-70 opened it");
}

/// Deleting the project whose cards show goes out to every project, not onto another's cards.
#[test]
fn deleting_the_project_zoomed_into_goes_out_to_every_project() {
    let mut app = tiled();
    app.on_key(key(KeyCode::Enter));
    assert_eq!(app.zoom(), Some(Zoom::Project));
    app.delete_project(0);
    assert_eq!(app.zoom(), Some(Zoom::All));
}

/// A session hidden by the tiles doesn't set the clipboard, nor have its new comments read when
/// another is opened: it isn't in front of the user.
#[test]
fn a_session_hidden_by_the_tiles_is_not_in_view() {
    let mut app = tiled();
    attach(&mut app, "ENG-52", SCREEN);
    app.sync_clipboard_owner();
    let tv = app.tickets.iter().find(|tv| tv.t.key == "ENG-52").unwrap();
    tv.session.as_ref().unwrap().output(b"\x1b]52;c;b25l\x07");
    app.take_clipboards();
    assert!(app.clipboard_out.is_empty(), "hidden, it may not set the clipboard");

    let i = index(&app, "ENG-52");
    let issue = app.tickets[i].jira.data.as_mut().unwrap();
    let c9 = crate::tracker::Comment { id: "c9".into(), ..issue.comments[0].clone() };
    issue.comments.insert(0, c9);
    app.on_key(key(KeyCode::Enter));
    let eng_53 = index(&app, "ENG-53");
    cursor_to(&mut app, eng_53);
    app.on_key(key(KeyCode::Enter));
    assert_eq!(selected(&app), "ENG-53");
    assert!(app.tickets[i].is_new_jira("c9"), "read while the tiles hid it");
}

/// Keys typed ahead at the tiles don't reach the session they open: Enter, Enter, Enter on the
/// one that needs you would answer its prompt unseen. Each one held starts the quiet period
/// again, so repeat can't outlast it; once the session's been drawn and no key has come for
/// `PICK_ARMS`, keys and pastes go to it. The prefix's commands work meanwhile.
#[test]
fn keys_typed_ahead_wait_for_the_session_to_show() {
    let mut app = tiled();
    let to_session = attach(&mut app, "ENG-52", SCREEN);
    for code in [KeyCode::Enter, KeyCode::Enter, KeyCode::Enter, KeyCode::Char('y')] {
        app.on_key(key(code));
    }
    app.on_paste("pasted");
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "ENG-52"));
    assert_eq!(sent(&to_session), "", "typed ahead, it reached the session");
    assert!(toast(&app).is_some_and(|t| t.contains("held a moment")), "{:?}", toast(&app));
    // Drawn, but keys keep coming: each starts the quiet period again.
    draw(&mut app, 160, 40);
    app.tiles.hold.end_at(std::time::Instant::now() + std::time::Duration::from_millis(10));
    app.on_key(key(KeyCode::Char('y')));
    assert_eq!(sent(&to_session), "");
    let restarted = app.tiles.hold.ends_in().unwrap() > std::time::Duration::from_millis(400);
    assert!(restarted, "a key held didn't start the quiet period again");
    // The prefix's commands don't wait.
    prefix(&mut app, KeyCode::Esc);
    assert_eq!(app.zoom(), Some(Zoom::Project));
    app.on_key(key(KeyCode::Enter));
    // Quiet long enough, but not drawn since: still waiting.
    app.tiles.hold.end_at(std::time::Instant::now());
    app.on_key(key(KeyCode::Char('y')));
    assert_eq!(sent(&to_session), "");
    armed(&mut app);
    app.on_key(key(KeyCode::Char('y')));
    app.on_paste("pasted");
    assert_eq!(sent(&to_session), "ypasted");
}

/// A click in the same batch as a zoom finds none of the last level's tiles: they were drawn for
/// another view.
#[test]
fn a_click_before_the_next_frame_finds_nothing_of_the_last_level() {
    let mut app = tiled();
    let (notes, _) = *app.tiles.hits.iter().find(|(_, h)| *h == Hit::Project(1)).unwrap();
    app.on_key(key(KeyCode::Enter));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), notes.x + 2, notes.y + 1);
    assert_eq!((app.zoom(), app.tile_project()), (Some(Zoom::Project), Some(0)));
}

/// The selected session, hidden by the tiles, sleeps as any other would, isn't started again
/// while hidden, and starts once it's opened.
#[test]
fn the_selected_session_hidden_by_the_tiles_sleeps_and_starts_once_opened() {
    let mut app = tiled();
    attach(&mut app, "ENG-52", SCREEN);
    let i = index(&app, "ENG-52");
    let tv = &mut app.tickets[i];
    (tv.status.state, tv.status.seen) = (AgentState::Done, true);
    tv.launch = Some("launch-1".into());
    app.sleep_tick(std::time::Instant::now() + std::time::Duration::from_secs(600 * 60));
    assert!(app.tickets[i].asleep, "hidden, it stayed awake as if in front of the user");
    crate::app::test_support::reaped(&mut app);
    app.poll_status();
    // Found held by `taskman resume` once it's started, so no CLI starts in the test.
    let outside = held_outside("ENG-52");
    app.ensure_selected_session();
    assert!(app.tickets[i].asleep, "started while the tiles hid it");
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    assert_eq!((app.zoom(), selected(&app)), (Some(Zoom::Session), "ENG-52"));
    app.ensure_selected_session();
    let tv = &app.tickets[i];
    assert!(!tv.asleep && tv.away == Some(Away::Outside), "opened, it wasn't started");
    drop(outside);
}

/// The selected session's output calls for frames only while it's on screen.
#[test]
fn output_hidden_by_the_tiles_calls_for_no_frame() {
    let mut app = tiled();
    attach(&mut app, "ENG-52", SCREEN);
    assert!(!app.selected_fresh(), "zoomed out, its output asked for a frame");
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    assert!(app.selected_fresh());
}

/// The needs-you view is in the sidebar layout: on the tiles `ctrl+a W` says so and changes
/// nothing; `ctrl+a L` from the view leaves it for the tiles, which then show nothing of it.
#[test]
fn the_needs_you_view_stays_in_the_sidebar_layout() {
    let mut app = tiled();
    prefix(&mut app, KeyCode::Char('W'));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(app.zoom(), Some(Zoom::All));
    assert!(toast(&app).is_some_and(|t| t.contains("in the sidebar layout")), "{:?}", toast(&app));
    assert_eq!(app.in_view(), None, "on the tiles no session is on screen");

    let mut app = acme_app();
    prefix(&mut app, KeyCode::Char('W'));
    assert!(matches!(app.mode, Mode::Answer(_)));
    prefix(&mut app, KeyCode::Char('L'));
    assert!(matches!(app.mode, Mode::Normal), "the view stayed open over the tiles");
    assert_eq!((app.zoom(), app.in_view()), (Some(Zoom::All), None));
}

/// `ctrl+a L` from the tiles shows the selected session in the sidebar layout: keys typed on are
/// held as when opening it from a card, until it's been drawn and the keyboard quiet. A hold
/// under way when the layout switches goes on.
#[test]
fn switching_to_the_sidebar_holds_keys_for_the_session_it_shows() {
    let mut app = tiled();
    let to_session = attach(&mut app, "ENG-52", SCREEN);
    let i = index(&app, "ENG-52");
    app.tickets[i].status.state = AgentState::Needs;
    prefix(&mut app, KeyCode::Char('L'));
    assert_eq!(app.zoom(), None);
    app.on_key(key(KeyCode::Enter));
    assert_eq!(sent(&to_session), "", "typed on at the switch, it reached the prompt");
    armed(&mut app);
    app.on_key(key(KeyCode::Enter));
    assert_eq!(sent(&to_session), "\r");

    // Opened from a card and held, then switched: still held.
    let mut app = tiled();
    let to_session = attach(&mut app, "ENG-52", SCREEN);
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    assert_eq!(app.zoom(), Some(Zoom::Session));
    prefix(&mut app, KeyCode::Char('L'));
    app.on_key(key(KeyCode::Char('y')));
    assert_eq!(sent(&to_session), "", "the switch dropped the hold");
}

/// While keys are held, the wheel doesn't reach a session that asked for the mouse, whose CLI
/// would read it as input, and `prefix a` doesn't type the prefix's key: as in the needs-you view.
#[test]
fn the_wheel_and_prefix_a_wait_for_the_hold_too() {
    let mut app = tiled();
    let to_session = attach(&mut app, "ENG-52", SCREEN);
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    super::sessions::print(&app, "ENG-52", b"\x1b[?1000h");
    draw(&mut app, 160, 40);
    let area = app.areas.claude;
    let (x, y) = (area.x + 2, area.y + 2);
    mouse(&mut app, MouseEventKind::ScrollUp, x, y);
    prefix(&mut app, KeyCode::Char('a'));
    // Such a CLI keeps its history itself, so `prefix PgUp` goes to it as a key: held too.
    prefix(&mut app, KeyCode::PageUp);
    assert_eq!(sent(&to_session), "");
    armed(&mut app);
    prefix(&mut app, KeyCode::Char('a'));
    assert_eq!(sent(&to_session), "\u{1}");
    mouse(&mut app, MouseEventKind::ScrollUp, x, y);
    assert!(sent(&to_session).len() > 1, "the wheel didn't reach it once armed");
    prefix(&mut app, KeyCode::PageUp);
    assert!(sent(&to_session).ends_with("\x1b[5~"), "{:?}", sent(&to_session));
}

/// A frame drawn under a dialog or the prefix's menu doesn't count as the session shown: the
/// menu sits over the pane's foot, where a prompt is. However long they stay up after a switch
/// to the sidebar, keys wait for a frame with nothing over the session, then a quiet moment.
#[test]
fn the_hold_counts_from_a_frame_with_nothing_over_the_session() {
    // The prefix's menu, Settings (which switches the layout too) and Help.
    for over in ["menu", "settings", "help"] {
        let mut app = tiled();
        let to_session = attach(&mut app, "ENG-52", SCREEN);
        let i = index(&app, "ENG-52");
        app.tickets[i].status.state = AgentState::Needs;
        match over {
            "menu" => {
                prefix(&mut app, KeyCode::Char('L'));
                app.on_key(ctrl('a'));
            }
            "settings" => {
                prefix(&mut app, KeyCode::Char(','));
                assert!(matches!(app.mode, Mode::Settings(_)));
                // As its Layout row does.
                app.set_layout(Layout::Sidebar);
            }
            _ => {
                prefix(&mut app, KeyCode::Char('L'));
                prefix(&mut app, KeyCode::Char('?'));
                assert!(matches!(app.mode, Mode::Help(_)));
            }
        }
        draw(&mut app, 160, 40);
        // Long enough over it that the quiet moment would be over.
        app.tiles.hold.end_at(std::time::Instant::now());
        app.on_key(key(KeyCode::Esc));
        assert!(matches!(app.mode, Mode::Normal) && !app.prefix, "{over} still up");
        draw(&mut app, 160, 40);
        app.on_key(key(KeyCode::Enter));
        assert_eq!(sent(&to_session), "", "{over}: the Enter reached the prompt");
    }
}
