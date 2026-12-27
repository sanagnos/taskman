use super::*;

// ---- the waiting-on-you queue (`prefix w`) ---------------------------------------------------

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

#[test]
fn the_queue_lists_every_waiting_session_oldest_first() {
    let mut app = acme_app();
    waits(&mut app, "ENG-53", 270, Some("cargo test"));
    waits(&mut app, "notes-writer", 900, None);
    // Waiting, with no time recorded: after the ones that have one.
    waits(&mut app, "ENG-61", 0, None);
    let i = index(&app, "ENG-61");
    app.tickets[i].status.waiting_since = None;
    // A finished turn is news, not a request.
    assert_eq!(app.tickets[index(&app, "acme-lead")].status.state, AgentState::Done);
    assert_eq!(rows(&app), ["notes-writer", "ENG-53", "ENG-61"]);
}

/// The queue shows the session chosen live, where its question is, though it was scrolled back.
#[test]
fn the_queue_returns_the_chosen_session_to_live() {
    let (mut app, _) = at_eng_52();
    waits(&mut app, "ENG-53", 270, Some("cargo test"));
    prefix(&mut app, KeyCode::Char(']'));
    let lines: String = (1..=500).map(|n| format!("line {n}\r\n")).collect();
    attach(&mut app, "ENG-53", &lines);
    prefix(&mut app, KeyCode::PageUp);
    prefix(&mut app, KeyCode::Char('['));
    draw(&mut app, 120, 30);
    prefix(&mut app, KeyCode::Char('w'));
    app.on_key(key(KeyCode::Enter));
    assert_eq!(selected(&app), "ENG-53");
    assert_eq!(app.tickets[app.sel].session.as_ref().unwrap().scrollback(), 0);
}

#[test]
fn enter_goes_to_the_chosen_session_and_closes_the_queue() {
    let (mut app, to_session) = at_eng_52();
    waits(&mut app, "ENG-53", 270, Some("cargo test"));
    waits(&mut app, "notes-writer", 900, None);
    draw(&mut app, 120, 30);
    prefix(&mut app, KeyCode::Char('w'));
    assert!(matches!(app.mode, Mode::Queue(_)));
    // Keys go to the list, not the session.
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(selected(&app), "ENG-53");
    assert_eq!(sent(&to_session), "");
}

#[test]
fn escape_closes_the_queue_and_keeps_the_selection() {
    let mut app = acme_app();
    waits(&mut app, "ENG-53", 270, None);
    let before = app.sel;
    prefix(&mut app, KeyCode::Char('w'));
    app.on_key(key(KeyCode::Esc));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(app.sel, before);
}

#[test]
fn with_nothing_waiting_the_queue_says_so() {
    let mut app = acme_app();
    for tv in &mut app.tickets {
        tv.status.state = AgentState::Idle;
    }
    prefix(&mut app, KeyCode::Char('w'));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(toast(&app), Some("Nothing needs you"));
}

/// The footer counts a finished turn apart from what needs you, and `prefix w`, which lists only
/// the latter, says where the finished ones are.
#[test]
fn the_footer_and_the_queue_agree_on_a_finished_turn() {
    let mut app = acme_app();
    for tv in &mut app.tickets {
        tv.status.state = AgentState::Idle;
    }
    let i = index(&app, "ENG-61");
    app.tickets[i].status.state = AgentState::Done;
    app.tickets[i].status.seen = false;
    let footer = draw(&mut app, 120, 30).lines().last().unwrap_or_default().to_string();
    assert!(footer.ends_with("● 1 finished \""), "{footer}");
    assert!(!footer.contains("needs you"), "{footer}");
    prefix(&mut app, KeyCode::Char('w'));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(toast(&app), Some("Nothing needs you; 1 finished: ctrl+a ctrl+a goes to it"));
    waits(&mut app, "ENG-53", 270, None);
    let footer = draw(&mut app, 120, 30).lines().last().unwrap_or_default().to_string();
    assert!(footer.ends_with("▲ 1 needs you · ● 1 finished \""), "{footer}");
    assert_eq!(rows(&app), ["ENG-53"]);
}

#[test]
fn a_session_that_stops_waiting_leaves_the_open_queue() {
    let mut app = acme_app();
    waits(&mut app, "ENG-53", 270, None);
    waits(&mut app, "notes-writer", 900, None);
    prefix(&mut app, KeyCode::Char('w'));
    app.on_key(key(KeyCode::Down));
    let i = index(&app, "ENG-53");
    app.tickets[i].status.state = AgentState::Working;
    // The chosen row is gone: Enter takes the last one left.
    app.on_key(key(KeyCode::Enter));
    assert_eq!(selected(&app), "notes-writer");
}

/// A ticket whose worktree couldn't be made waits for the user as a session that asks something
/// does: on its card, in the counts, the jump and the list. Not while the worktree is being made.
#[test]
fn a_ticket_whose_worktree_failed_needs_you() {
    let mut app = acme_app();
    let before = rows(&app).len();
    let (i, folder) = failed_worktree(&mut app);
    assert!(rows(&app).contains(&"ENG-5"), "{:?}", rows(&app));
    assert_eq!(rows(&app).len(), before + 1);
    let badge = crate::ui::badge_of(&app.tickets[i]);
    assert_eq!(badge, Some(crate::app::tiles::Tally::Needs), "its card");
    let needs = app.wanting().0;
    app.select(index(&app, "ENG-61"));
    assert_eq!(app.wanting().0, needs + 1, "another ticket's now");
    // The reason comes from git: cut, and shown as text only.
    let pending = app.tickets[i].t.pending_worktree.as_mut().unwrap();
    pending.error = Some(format!("\u{1b}[31mbad\u{202e} {}", "x".repeat(400)));
    prefix(&mut app, KeyCode::Char('w'));
    let screen = draw(&mut app, 120, 40);
    assert!(screen.contains("couldn't create its worktree: "), "{screen}");
    assert!(!screen.contains('\u{1b}') && !screen.contains('\u{202e}'), "{screen}");
    app.on_key(key(KeyCode::Esc));

    // A wait of its session's before the worktree went isn't this one's.
    app.tickets[i].status.waiting_since = Some(1);
    assert_eq!(rows(&app).last(), Some(&"ENG-5"));
    // In the needs-you view its pane names no key that would act on the selected ticket.
    let others: Vec<usize> = app.queue().into_iter().filter(|&n| n != i).collect();
    for n in others {
        app.tickets[n].status.state = AgentState::Idle;
    }
    prefix(&mut app, KeyCode::Char('W'));
    let screen = draw(&mut app, 120, 40);
    assert!(screen.contains("Couldn't create a worktree for ENG-5"), "{screen}");
    assert!(screen.contains("Enter to go to it"), "{screen}");
    assert!(!screen.contains("try again") && !screen.contains("main checkout"), "{screen}");
    prefix(&mut app, KeyCode::Enter);
    assert_eq!(selected(&app), "ENG-5");
    // The jump to the next goes on from it to a finished turn, rather than staying.
    let done = index(&app, "ENG-61");
    (app.tickets[done].status.state, app.tickets[done].status.seen) = (AgentState::Done, false);
    let also = index(&app, "ENG-70");
    let error = Some("no space left on device".into());
    app.tickets[also].t.pending_worktree =
        Some(store::PendingWorktree { error, ..Default::default() });
    app.select(i);
    let mut went = Vec::new();
    for _ in 0..app.tickets.len() {
        prefix(&mut app, KeyCode::Tab);
        went.push(selected(&app).to_string());
    }
    assert!(went.iter().any(|k| k == "ENG-61"), "{went:?}");
    app.tickets[also].t.pending_worktree = None;

    // Tried again: nothing to ask while git runs, nor once it's made.
    app.select(i);
    std::fs::remove_dir(&folder).unwrap();
    app.on_key(key(KeyCode::Enter));
    assert!(!rows(&app).contains(&"ENG-5"));
    app.resume_worktrees();
    assert!(app.tickets[i].creating);
    assert!(!rows(&app).contains(&"ENG-5") && !app.tickets[i].needs_attention());
    settle_until(&mut app, |app| !app.tickets[i].creating);
    assert!(app.tickets[i].t.pending_worktree.is_none());
    assert!(!rows(&app).contains(&"ENG-5") && !app.tickets[i].needs_attention());
}
