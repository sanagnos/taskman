use super::*;
use std::time::Instant;

// ---- the needs-you view (`prefix W`) ---------------------------------------------------------

/// Makes `key` wait on a permission prompt that began `secs` ago, asking for `input`.
fn waits(app: &mut App, key: &str, secs: i64, input: Option<&str>) {
    let i = index(app, key);
    let st = &mut app.tickets[i].status;
    st.state = AgentState::Needs;
    st.permission = input.is_some();
    st.tool = input.map(|_| "Bash".into());
    st.input = input.map(str::to_string);
    st.waiting_since = Some(crate::util::now() - secs);
}

fn rows(app: &App) -> Vec<&str> {
    app.queue().into_iter().map(|i| app.tickets[i].t.key.as_str()).collect()
}

/// The key of the session the view shows.
fn shown(app: &App) -> Option<&str> {
    app.answer_shown().map(|i| app.tickets[i].t.key.as_str())
}

/// Lets the time the session shown takes no keys pass, as if it had: the next key or tick finds
/// it armed.
fn armed(app: &mut App) {
    let Mode::Answer(q) = &mut app.mode else { panic!("the view isn't open") };
    q.arming = q.arming.map(|_| Instant::now());
}

fn arming(app: &App) -> bool {
    matches!(&app.mode, Mode::Answer(q) if q.arming.is_some())
}

/// The view open on ENG-52 and ENG-53, both waiting with a session here, ENG-52 the longer; the
/// selection on ENG-61, which waits on nothing.
fn two_waiting() -> (App, crate::session::fake::Sent, crate::session::fake::Sent) {
    let mut app = acme_app();
    for tv in &mut app.tickets {
        tv.status.state = AgentState::Idle;
    }
    draw(&mut app, 120, 30);
    let at_52 = attach(&mut app, "ENG-52", SCREEN);
    let at_53 = attach(&mut app, "ENG-53", SCREEN);
    waits(&mut app, "ENG-52", 900, Some("cargo test"));
    waits(&mut app, "ENG-53", 270, None);
    app.select(index(&app, "ENG-61"));
    draw(&mut app, 120, 30);
    prefix(&mut app, KeyCode::Char('W'));
    (app, at_52, at_53)
}

#[test]
fn keys_go_to_the_session_shown_once_it_is_armed() {
    let (mut app, at_52, at_53) = two_waiting();
    assert!(matches!(app.mode, Mode::Answer(_)));
    assert_eq!(shown(&app), Some("ENG-52"));
    assert!(arming(&app));
    type_text(&mut app, "1");
    app.on_key(key(KeyCode::Enter));
    assert_eq!(sent(&at_52), "");
    armed(&mut app);
    // A question, which only its hook says is answered: the keys can't answer it as they go.
    let i = index(&app, "ENG-52");
    app.tickets[i].status.permission = false;
    // ↑/↓, Tab, Esc, digits and Enter are the prompt's own keys.
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Tab));
    type_text(&mut app, "2");
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Esc));
    assert_eq!(sent(&at_52), "\x1b[B\t2\r\x1b");
    assert_eq!(sent(&at_53), "");
    assert_eq!(selected(&app), "ENG-61");
    assert_eq!(shown(&app), Some("ENG-52"), "the keys moved no row");
}

/// The prefix's arrows choose a row; a row picked takes no keys for a moment either.
#[test]
fn the_prefix_and_the_arrows_choose_a_row() {
    let (mut app, at_52, at_53) = two_waiting();
    armed(&mut app);
    prefix(&mut app, KeyCode::Down);
    assert_eq!(shown(&app), Some("ENG-53"));
    assert!(arming(&app));
    type_text(&mut app, "1");
    assert_eq!(sent(&at_53), "");
    armed(&mut app);
    type_text(&mut app, "1");
    assert_eq!(sent(&at_53), "1");
    // Past the last row stays there, armed.
    prefix(&mut app, KeyCode::Down);
    assert!(!arming(&app));
    prefix(&mut app, KeyCode::Up);
    assert_eq!(shown(&app), Some("ENG-52"));
    assert_eq!(sent(&at_52), "");
}

/// The session shown is drawn as it is when selected, with its own ticket's panels: an agent with
/// none, shown while a ticket with both is selected, keeps the full-width pane it has when
/// selected, and neither terminal changes size.
#[test]
fn the_session_shown_keeps_the_size_it_has_when_selected() {
    let mut app = acme_app();
    for tv in &mut app.tickets {
        tv.status.state = AgentState::Idle;
    }
    let size = |app: &App, key: &str| app.tickets[index(app, key)].session.as_ref().unwrap().size();
    // Each session made at the size its pane has when it's selected.
    app.select(index(&app, "notes-writer"));
    draw(&mut app, 120, 30);
    attach(&mut app, "notes-writer", SCREEN);
    app.select(index(&app, "ENG-52"));
    draw(&mut app, 120, 30);
    attach(&mut app, "ENG-52", SCREEN);
    let (agent, ticket) = (size(&app, "notes-writer"), size(&app, "ENG-52"));
    assert_ne!(agent, ticket, "the ticket's panels narrow its pane; the agent has none");
    waits(&mut app, "notes-writer", 300, None);
    prefix(&mut app, KeyCode::Char('W'));
    assert_eq!(shown(&app), Some("notes-writer"));
    draw(&mut app, 120, 30);
    assert_eq!(size(&app, "notes-writer"), agent);
    assert_eq!(size(&app, "ENG-52"), ticket);
    assert_eq!((app.areas.claude.height, app.areas.claude.width), agent);
    assert_eq!(selected(&app), "ENG-52");
    // Back where you were, the selected one's pane is its own again.
    prefix(&mut app, KeyCode::Char('W'));
    draw(&mut app, 120, 30);
    assert_eq!(size(&app, "ENG-52"), ticket);
    assert_eq!(size(&app, "notes-writer"), agent);
}

/// The clipboard follows what's on screen: the session shown may set it, and the selected one,
/// hidden behind the view, may not.
#[test]
fn only_the_session_shown_sets_the_clipboard() {
    let (mut app, _, _) = two_waiting();
    attach(&mut app, "ENG-61", SCREEN);
    app.sync_clipboard_owner();
    // Put on screen by its own prompt, the session shown can't copy until the user chooses it.
    super::sessions::print(&app, "ENG-52", b"\x1b]52;c;b25l\x07");
    app.take_clipboards();
    assert!(app.clipboard_out.is_empty());
    assert_eq!(
        toast(&app),
        Some("ENG-52 tried to copy before you'd chosen it; copy again once you have")
    );
    // A key sent to it chooses it; the selected one behind the view still can't copy.
    armed(&mut app);
    let i = index(&app, "ENG-52");
    app.tickets[i].status.permission = false;
    app.on_key(key(KeyCode::Down));
    app.sync_clipboard_owner();
    super::sessions::print(&app, "ENG-52", b"\x1b]52;c;b25l\x07");
    super::sessions::print(&app, "ENG-61", b"\x1b]52;c;dHdv\x07");
    app.take_clipboards();
    assert_eq!(decoded(&app.clipboard_out), ["one"]);
    // Selecting it takes leaving the view first, and the warning says how.
    assert_eq!(
        toast(&app),
        Some(
            "ENG-61 tried to copy behind the needs-you view; ctrl+a W leaves it, then select it \
             and copy again"
        )
    );
}

/// What's on screen is seen, as each tick marks it: the session shown, not the selected one
/// hidden behind the view.
#[test]
fn the_session_shown_is_seen_and_the_selected_one_behind_the_view_is_not() {
    let (mut app, _, _) = two_waiting();
    let (shown_i, sel) = (index(&app, "ENG-52"), app.sel);
    for i in [shown_i, sel] {
        app.tickets[i].status.seen = false;
        app.tickets[i].new = true;
    }
    app.mark_in_view_seen();
    assert!(app.tickets[shown_i].status.seen && !app.tickets[shown_i].new);
    assert!(!app.tickets[sel].status.seen && app.tickets[sel].new);
    // Back out of the view, the selected one is on screen again.
    prefix(&mut app, KeyCode::Char('W'));
    app.mark_in_view_seen();
    assert!(app.tickets[sel].status.seen && !app.tickets[sel].new);
}

/// A session in another terminal, shown as no other waited, gives way to one that can be answered
/// once it starts waiting, held as any that shows by itself; one the user picked stays.
#[test]
fn a_session_elsewhere_gives_way_to_one_that_can_be_answered() {
    let (mut app, _, _) = two_waiting();
    prefix(&mut app, KeyCode::Char('W'));
    let i = index(&app, "ENG-53");
    app.tickets[i].status.state = AgentState::Idle;
    let i = index(&app, "ENG-52");
    app.tickets[i].session = None;
    app.tickets[i].away = Some(Away::Outside);
    prefix(&mut app, KeyCode::Char('W'));
    assert_eq!(shown(&app), Some("ENG-52"));
    armed(&mut app);
    app.follow_answer();
    waits(&mut app, "ENG-53", 60, None);
    app.follow_answer();
    assert_eq!(shown(&app), Some("ENG-53"));
    assert!(arming(&app));
    // Picked by the user, the one elsewhere stays shown.
    prefix(&mut app, KeyCode::Up);
    assert_eq!(shown(&app), Some("ENG-52"));
    app.follow_answer();
    assert_eq!(shown(&app), Some("ENG-52"));
}

/// The selected session, hidden behind the view, isn't taken for watched: a turn of its that
/// ends gets its finished mark, and one that starts waiting rings the bell; the session shown is
/// the one taken as seen.
#[test]
fn the_selected_session_behind_the_view_is_not_watched() {
    let (mut app, _, _) = two_waiting();
    attach(&mut app, "ENG-61", SCREEN);
    let i = index(&app, "ENG-61");
    app.tickets[i].launch = Some("1-7".into());
    app.tickets[i].status.state = AgentState::Working;
    super::sessions::write_status(
        "ENG-61",
        &super::sessions::record("done", "sid-61", Some("1-7")),
    );
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Done);
    assert!(!app.tickets[i].status.seen, "finished while out of sight");
    let footer = draw(&mut app, 120, 30).lines().last().unwrap_or_default().to_string();
    assert!(footer.contains("● 1 finished"), "{footer}");
    app.bell = false;
    app.tickets[i].status.state = AgentState::Needs;
    app.started_waiting(i);
    assert!(app.bell);
    // The one shown is on screen: no bell for it.
    app.bell = false;
    app.started_waiting(index(&app, "ENG-52"));
    assert!(!app.bell);
}

/// The view opens on the longest-waiting session that can take keys, and lists one running in
/// another terminal all the same.
#[test]
fn the_view_opens_on_a_session_that_can_take_keys() {
    let (mut app, _, _) = two_waiting();
    prefix(&mut app, KeyCode::Char('W'));
    let i = index(&app, "ENG-52");
    app.tickets[i].session = None;
    app.tickets[i].away = Some(Away::Outside);
    prefix(&mut app, KeyCode::Char('W'));
    assert_eq!(rows(&app), ["ENG-52", "ENG-53"]);
    assert_eq!(shown(&app), Some("ENG-53"));
}

/// The sidebar's count and the footer's agree in the view: every session that needs you, the
/// one shown and the selected one among them.
#[test]
fn the_view_and_its_footer_count_the_same() {
    let (mut app, _, _) = two_waiting();
    waits(&mut app, "ENG-61", 60, None);
    let screen = draw(&mut app, 120, 30);
    let footer = screen.lines().last().unwrap_or_default();
    assert!(screen.contains("Needs you · 3"), "{screen}");
    assert!(footer.contains("▲ 3 need you"), "{footer}");
}

/// `prefix Enter` goes to the session shown, live; `prefix W` goes back to where you were.
#[test]
fn the_prefix_and_enter_go_to_the_session_and_shift_w_goes_back() {
    let (mut app, at_52, _) = two_waiting();
    let lines: String = (1..=500).map(|n| format!("line {n}\r\n")).collect();
    app.tickets[index(&app, "ENG-53")].session.as_ref().unwrap().output(lines.as_bytes());
    app.tickets[index(&app, "ENG-53")].session.as_ref().unwrap().scroll(40);
    prefix(&mut app, KeyCode::Down);
    // The view shows it live, where its question is.
    assert_eq!(app.tickets[index(&app, "ENG-53")].session.as_ref().unwrap().scrollback(), 0);
    prefix(&mut app, KeyCode::Char('W'));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(selected(&app), "ENG-61");
    prefix(&mut app, KeyCode::Char('W'));
    prefix(&mut app, KeyCode::Enter);
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(selected(&app), "ENG-52");
    assert_eq!(sent(&at_52), "");
}

/// Another command leaves the view and runs, on the selection.
#[test]
fn another_command_leaves_the_view_and_runs() {
    let (mut app, _, _) = two_waiting();
    prefix(&mut app, KeyCode::Char('?'));
    assert!(matches!(app.mode, Mode::Help(_)));
    // `prefix w`, the popover, among them.
    let (mut app, _, _) = two_waiting();
    prefix(&mut app, KeyCode::Char('w'));
    assert!(matches!(app.mode, Mode::Queue(_)));
    let (mut app, _, _) = two_waiting();
    // `prefix Esc` cancels the prefix alone.
    prefix(&mut app, KeyCode::Esc);
    assert!(matches!(app.mode, Mode::Answer(_)));
}

/// `prefix a` types the prefix's key into the session shown, once it's armed.
#[test]
fn the_prefix_and_a_types_the_prefix_into_the_session_shown() {
    let (mut app, at_52, _) = two_waiting();
    prefix(&mut app, KeyCode::Char('a'));
    assert_eq!(sent(&at_52), "");
    armed(&mut app);
    prefix(&mut app, KeyCode::Char('a'));
    assert_eq!(sent(&at_52), "\x01");
}

/// A paste goes to the session shown too, armed.
#[test]
fn a_paste_goes_to_the_session_shown() {
    let (mut app, at_52, at_53) = two_waiting();
    app.on_paste("run it once");
    assert_eq!(sent(&at_52), "");
    armed(&mut app);
    app.on_paste("run it once");
    assert_eq!(sent(&at_52), "run it once");
    assert_eq!(sent(&at_53), "");
}

/// Once the session shown stops waiting, answered here or anywhere, the next one shows, and
/// takes no keys for a moment: what was typed for the first lands in neither.
#[test]
fn the_next_session_shows_once_the_one_shown_is_answered() {
    let (mut app, at_52, at_53) = two_waiting();
    armed(&mut app);
    type_text(&mut app, "1");
    // The prompt's answer reaches the session; its hook says so.
    let i = index(&app, "ENG-52");
    app.tickets[i].status.state = AgentState::Working;
    type_text(&mut app, "1");
    app.on_key(key(KeyCode::Enter));
    assert_eq!(shown(&app), Some("ENG-53"));
    assert!(arming(&app));
    assert_eq!(sent(&at_52), "1");
    assert_eq!(sent(&at_53), "");
    assert_eq!(rows(&app), ["ENG-53"]);
    armed(&mut app);
    app.follow_answer();
    assert!(!arming(&app));
}

/// The list follows the sessions: one that starts waiting joins it, the one shown staying.
#[test]
fn a_session_that_starts_waiting_joins_the_open_view() {
    let (mut app, _, _) = two_waiting();
    waits(&mut app, "notes-writer", 2000, None);
    app.follow_answer();
    assert_eq!(rows(&app), ["notes-writer", "ENG-52", "ENG-53"]);
    assert_eq!(shown(&app), Some("ENG-52"));
    let screen = draw(&mut app, 120, 30);
    assert!(screen.contains("Needs you · 3"), "{screen}");
}

/// A session shown that ends, or is closed, leaves the view as an answered one does; the last one
/// gone leaves the view open, saying so, and keys reach no session.
#[test]
fn the_view_stays_open_once_nothing_waits() {
    let (mut app, _, at_53) = two_waiting();
    let i = index(&app, "ENG-52");
    app.tickets.remove(i);
    app.follow_answer();
    assert_eq!(shown(&app), Some("ENG-53"));
    let i = index(&app, "ENG-53");
    app.tickets[i].status.state = AgentState::Exited;
    app.follow_answer();
    assert_eq!(shown(&app), None);
    assert!(matches!(app.mode, Mode::Answer(_)));
    type_text(&mut app, "1");
    assert_eq!(sent(&at_53), "");
    let screen = draw(&mut app, 120, 30);
    assert!(screen.contains("Nothing needs you now"), "{screen}");
    // One that starts waiting then shows there, armed.
    waits(&mut app, "ENG-61", 30, None);
    app.follow_answer();
    assert_eq!(shown(&app), Some("ENG-61"));
    assert!(arming(&app));
}

/// The view holds the session it shows by its id, so tickets shifting don't move the keys.
#[test]
fn the_session_shown_is_held_by_its_id() {
    let (mut app, at_52, _) = two_waiting();
    armed(&mut app);
    let first = app.tickets.remove(0);
    assert_ne!(first.t.key, "ENG-52");
    app.tickets.push(first);
    type_text(&mut app, "1");
    assert_eq!(sent(&at_52), "1");
}

/// A session that waits but doesn't run here (in another terminal) takes no keys, and says where
/// to answer it.
#[test]
fn a_session_running_elsewhere_takes_no_keys() {
    let mut app = acme_app();
    draw(&mut app, 120, 30);
    waits(&mut app, "ENG-53", 270, None);
    let i = index(&app, "ENG-53");
    app.tickets[i].session = None;
    app.tickets[i].away = Some(Away::Outside);
    prefix(&mut app, KeyCode::Char('W'));
    armed(&mut app);
    app.on_key(key(KeyCode::Enter));
    assert_eq!(toast(&app), Some("ENG-53 isn't running here: ctrl+a Enter goes to it"));
    assert!(matches!(app.mode, Mode::Answer(_)));
}

/// A click on a row shows its session, armed; the wheel over the list scrolls it.
#[test]
fn a_click_on_a_row_shows_its_session() {
    let (mut app, _, _) = two_waiting();
    draw(&mut app, 120, 30);
    let (rect, _) = app.sidebar_hits[1];
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), rect.x + 1, rect.y + 1);
    assert_eq!(shown(&app), Some("ENG-53"));
    assert!(arming(&app));
    assert_eq!(selected(&app), "ENG-61");
}

#[test]
fn with_nothing_waiting_the_view_says_so() {
    let mut app = acme_app();
    for tv in &mut app.tickets {
        tv.status.state = AgentState::Idle;
    }
    prefix(&mut app, KeyCode::Char('W'));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(toast(&app), Some("Nothing needs you"));
}

/// How long the session shown takes no keys yet.
fn held_for(app: &App) -> std::time::Duration {
    let Mode::Answer(q) = &app.mode else { panic!("the view isn't open") };
    q.arming.map_or(std::time::Duration::ZERO, |t| t.saturating_duration_since(Instant::now()))
}

/// Typing that goes on across a move to the next session reaches it only after a pause as long as
/// the hold: each key dropped while held starts the hold again, so an Enter typed for the last
/// one never approves the next one's prompt.
#[test]
fn typing_across_a_move_to_the_next_session_waits_for_a_pause() {
    let (mut app, at_52, at_53) = two_waiting();
    armed(&mut app);
    let i = index(&app, "ENG-52");
    app.tickets[i].status.permission = false;
    type_text(&mut app, "use ");
    assert_eq!(sent(&at_52), "use ");
    // ENG-52 stops waiting while the user types; ENG-53 waits on a permission prompt.
    app.tickets[i].status.state = AgentState::Working;
    waits(&mut app, "ENG-53", 270, Some("rm -rf build"));
    for c in "v2 then commit".chars() {
        // Most of the hold has passed since the last key, but not all of it.
        if let Mode::Answer(q) = &mut app.mode
            && q.arming.is_some()
        {
            q.arming = Some(Instant::now() + std::time::Duration::from_millis(50));
        }
        app.on_key(key(KeyCode::Char(c)));
        assert_eq!(shown(&app), Some("ENG-53"));
        assert!(held_for(&app) > std::time::Duration::from_millis(1400), "{c}: not restarted");
    }
    app.on_key(key(KeyCode::Enter));
    assert_eq!(sent(&at_53), "", "a key reached the next session in the middle of typing");
    assert_eq!(app.tickets[index(&app, "ENG-53")].status.state, AgentState::Needs);
    // A paste dropped while held starts it again too.
    app.on_paste("y");
    assert!(held_for(&app) > std::time::Duration::from_millis(1400));
    // Once the keyboard has been quiet for the hold, the next key goes through.
    armed(&mut app);
    app.on_key(key(KeyCode::Esc));
    assert_eq!(sent(&at_53), "\x1b");
    assert_eq!(sent(&at_52), "use ");
}

/// While the session shown takes no keys, the wheel doesn't reach it either: a program that asked
/// for the mouse gets nothing until the hold ends.
#[test]
fn the_wheel_reaches_the_session_shown_only_once_it_is_armed() {
    let (mut app, at_52, _) = two_waiting();
    super::sessions::print(&app, "ENG-52", b"\x1b[?1000h");
    let area = app.areas.claude;
    let (x, y) = (area.x + 2, area.y + 2);
    mouse(&mut app, MouseEventKind::ScrollUp, x, y);
    assert_eq!(sent(&at_52), "");
    armed(&mut app);
    app.follow_answer();
    mouse(&mut app, MouseEventKind::ScrollUp, x, y);
    assert!(!sent(&at_52).is_empty());
}

/// A key another project has too is named with its project, in the list and in the footer that
/// says where keys go.
#[test]
fn a_key_another_project_has_is_named_with_its_project() {
    let (mut app, _, _) = two_waiting();
    let i = index(&app, "ENG-70");
    app.tickets[i].t.key = "ENG-52".into();
    app.tickets[i].t.repo = "/src/notes".into();
    let shown_i = app.answer_shown().unwrap();
    assert_eq!(app.answer_name(shown_i), "acme/ENG-52");
    assert_eq!(app.answer_name(i), "notes/ENG-52");
    assert_eq!(app.answer_name(index(&app, "ENG-53")), "ENG-53");
    armed(&mut app);
    app.follow_answer();
    let screen = draw(&mut app, 120, 30);
    let footer = screen.lines().last().unwrap_or_default();
    assert!(footer.contains("go to acme/ENG-52"), "{footer}");
    assert!(screen.contains(" acme/ENG-52"), "{screen}");
}

/// A key that doesn't reach the session shown, which runs in another terminal, doesn't choose it:
/// it still gives way to one that can be answered here.
#[test]
fn a_key_for_a_session_elsewhere_does_not_choose_it() {
    let (mut app, _, at_53) = two_waiting();
    prefix(&mut app, KeyCode::Char('W'));
    let i = index(&app, "ENG-53");
    app.tickets[i].status.state = AgentState::Idle;
    let i = index(&app, "ENG-52");
    app.tickets[i].session = None;
    app.tickets[i].away = Some(Away::Outside);
    prefix(&mut app, KeyCode::Char('W'));
    assert_eq!(shown(&app), Some("ENG-52"));
    armed(&mut app);
    app.follow_answer();
    type_text(&mut app, "1");
    assert_eq!(toast(&app), Some("ENG-52 isn't running here: ctrl+a Enter goes to it"));
    assert!(!app.answer_may_copy());
    waits(&mut app, "ENG-53", 60, None);
    app.follow_answer();
    assert_eq!(shown(&app), Some("ENG-53"));
    assert_eq!(sent(&at_53), "");
}

/// Agents by the same name in two projects by the same name are told apart as their sessions'
/// names are, by the start of each folder's hash.
#[test]
fn agents_in_two_projects_by_the_same_name_are_told_apart() {
    let (mut app, _, _) = two_waiting();
    let writer = index(&app, "notes-writer");
    let mut other = app.tickets[writer].t.clone();
    other.repo = "/src/notes-copy".into();
    other.cwd = "/src/notes-copy".into();
    let mut project = app.projects.iter().find(|p| p.name == "notes").unwrap().clone();
    project.repo = "/src/notes-copy".into();
    app.projects.push(project);
    app.tickets.push(crate::app::TicketView::new(other));
    let names = [app.answer_name(writer), app.answer_name(app.tickets.len() - 1)];
    assert_ne!(names[0], names[1]);
    for name in &names {
        assert!(name.starts_with("✦ notes-") && name.ends_with("/writer"), "{name}");
    }
}
