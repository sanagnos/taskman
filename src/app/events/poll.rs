use super::*;
use crate::app::poll::{remove_status_at, remove_status_files};
use crate::app::test_support::notifications;
use crate::limits;
use crate::notify;
use crate::store::Cli;
use std::sync::atomic::Ordering;

// ---- a session that starts waiting on you (`App::started_waiting`) ------------------------------

/// Makes `key` start waiting on a permission prompt, as the status poll does.
fn starts_waiting(app: &mut App, key: &str) {
    let i = index(app, key);
    app.tickets[i].status.state = AgentState::Needs;
    app.tickets[i].status.permission = true;
    app.started_waiting(i);
}

#[test]
fn a_session_that_starts_waiting_notifies_you_while_you_are_away() {
    let mut app = acme_app();
    let shown = notifications(&mut app);
    // Focused: the sidebar shows it, and the bell rings for one out of sight.
    app.focused = Some(true);
    starts_waiting(&mut app, "ENG-53");
    assert!(app.bell && shown.lock().unwrap().is_empty());
    // Away: the session on screen too, which no bell is for.
    app.bell = false;
    app.focused = Some(false);
    starts_waiting(&mut app, "ENG-52");
    settle(&mut app);
    assert!(!app.bell);
    assert_eq!(*shown.lock().unwrap(), ["ENG-52 needs you: a permission prompt"]);
    // No desktop command showed it: it goes to the terminal on the next frame.
    let escape = app.notify_out.pop().unwrap();
    assert!(escape.contains("\x1b]9;taskman · ENG-52 needs you: a permission prompt\x07"));
    // An agent goes by its name.
    starts_waiting(&mut app, "acme-lead");
    settle(&mut app);
    assert_eq!(shown.lock().unwrap()[1], "lead needs you: a permission prompt");
}

#[test]
fn without_focus_reports_only_a_session_out_of_sight_notifies() {
    let mut app = acme_app();
    let shown = notifications(&mut app);
    assert_eq!(app.focused, None);
    starts_waiting(&mut app, "ENG-52");
    assert!(shown.lock().unwrap().is_empty());
    starts_waiting(&mut app, "ENG-53");
    settle(&mut app);
    assert_eq!(*shown.lock().unwrap(), ["ENG-53 needs you: a permission prompt"]);
}

#[test]
fn notifications_turned_off_send_none() {
    let mut app = acme_app();
    let shown = notifications(&mut app);
    app.config.notify = notify::Setting::Off;
    app.focused = Some(false);
    starts_waiting(&mut app, "ENG-53");
    // The bell still rings.
    assert!(app.bell);
    assert!(shown.lock().unwrap().is_empty() && app.notify_out.is_empty());
}

// ---- an approval Codex's reviewer may answer (`Status::review`) ---------------------------------

/// Writes the record Codex's PermissionRequest hook writes for `key`, and polls it.
fn asks_approval(app: &mut App, key: &str) {
    let mut rec = crate::hook::status_record(
        crate::status_file::HookState::Needs,
        Some("sid-1"),
        None,
        "Run the tests",
        1,
    );
    rec.reason = Some(crate::status_file::Reason::Permission);
    let path = store::status_file("/src/acme".as_ref(), key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, rec.to_string()).unwrap();
    let i = index(app, key);
    app.tickets[i].status.mtime = None;
    app.poll_status();
}

/// Draws `screen` over what the session showed.
fn shows(app: &App, key: &str, screen: &str) {
    let s = app.tickets[index(app, key)].session.as_ref().unwrap();
    s.output(format!("\x1b[2J\x1b[H{}", screen.replace('\n', "\r\n")).as_bytes());
}

const REVIEWING: &str =
    "› Run the tests\n\n• Reviewing approval request (2s • esc to interrupt)\n  └ cargo test\n";
const CODEX_PROMPT: &str = "  Would you like to run the following command?\n\n  $ cargo test\n\n› 1. Yes, proceed (y)\n  2. No, and tell Codex what to do differently (esc)\n\n  Press enter to confirm or esc to cancel\n";

#[test]
fn an_approval_codexs_reviewer_decides_neither_rings_nor_notifies() {
    let mut app = acme_app();
    let shown = notifications(&mut app);
    app.focused = Some(false);
    lay_out(&mut app, 160, 40);
    attach(&mut app, "ENG-61", REVIEWING);
    asks_approval(&mut app, "ENG-61");
    let i = index(&app, "ENG-61");
    // The hook has fired, and Codex's reviewer has the request: working, with no bell.
    for _ in 0..3 {
        app.poll_status();
        assert_eq!(app.tickets[i].status.state, AgentState::Working);
    }
    // The reviewer approved it: the line goes and the command runs, with no hook till it ends.
    shows(&app, "ENG-61", "• Working (5s • esc to interrupt)\n");
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Working);
    assert!(!app.bell && shown.lock().unwrap().is_empty() && app.notify_out.is_empty());
}

#[test]
fn an_approval_codex_asks_you_rings_and_notifies() {
    let mut app = acme_app();
    let shown = notifications(&mut app);
    app.focused = Some(false);
    lay_out(&mut app, 160, 40);
    // No reviewer: Codex's prompt shows as the hook fires.
    attach(&mut app, "ENG-61", CODEX_PROMPT);
    asks_approval(&mut app, "ENG-61");
    let i = index(&app, "ENG-61");
    assert_eq!(app.tickets[i].status.state, AgentState::Needs);
    assert!(app.bell && !app.tickets[i].status.seen);
    settle(&mut app);
    assert_eq!(*shown.lock().unwrap(), ["ENG-61 needs you: a permission prompt"]);
    // The reviewer handed it over: its line goes, and Codex's prompt shows.
    app.bell = false;
    shows(&app, "ENG-61", REVIEWING);
    asks_approval(&mut app, "ENG-61");
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Working);
    shows(&app, "ENG-61", CODEX_PROMPT);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Needs);
    assert!(app.bell);
    // Claude has no reviewer: its prompt needs you as the hook fires, whatever the screen shows.
    app.bell = false;
    attach(&mut app, "ENG-53", REVIEWING);
    let j = index(&app, "ENG-53");
    app.tickets[j].status.state = AgentState::Working;
    asks_approval(&mut app, "ENG-53");
    assert_eq!(app.tickets[j].status.state, AgentState::Needs);
    assert!(app.bell);
}

#[test]
fn an_outside_codex_approval_needs_you_once_no_reviewer_shows() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    let i = index(&app, "ENG-61");
    // `taskman resume` runs it in another terminal: no screen here to read.
    let outside = held_outside("ENG-61");
    app.poll_status();
    assert_eq!(app.tickets[i].away, Some(Away::Outside));
    asks_approval(&mut app, "ENG-61");
    assert_eq!(app.tickets[i].status.state, AgentState::Working);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Needs);
    assert!(app.bell && app.queue().contains(&i));
    drop(outside);
}

// ---- a CLI's question about trusting its folder (`Status::trust`) ------------------------------

const CLAUDE_TRUST: &str = " Accessing workspace:\n\n /src/acme\n\n Quick safety check: Is this a project you created or one you trust?\n\n ❯ No, exit\n   Yes, I trust this folder\n\n Enter to confirm · Esc to cancel\n";
const CODEX_TRUST: &str = "  Folder access\n  /src/acme\n\n  Trust this folder? Codex can read, edit, and run files here.\n\n› 1. Trust and continue\n  2. Quit\n\n  enter continue · esc quit\n";

/// Starts `key`'s session afresh, showing `screen`: no hook has fired yet.
fn starts_showing(app: &mut App, key: &str, screen: &str) -> usize {
    attach(app, key, screen);
    let i = index(app, key);
    app.tickets[i].status.started();
    i
}

#[test]
fn a_session_asking_to_trust_its_folder_needs_you() {
    let mut app = acme_app();
    let shown = notifications(&mut app);
    app.focused = Some(false);
    lay_out(&mut app, 160, 40);
    for (key, screen) in [("ENG-53", CLAUDE_TRUST), ("ENG-61", CODEX_TRUST)] {
        let i = starts_showing(&mut app, key, screen);
        app.bell = false;
        app.poll_status();
        let status = &app.tickets[i].status;
        assert_eq!(
            (status.state, status.message.as_str()),
            (AgentState::Needs, "asks to trust its folder")
        );
        assert!(app.bell && !status.seen && status.waiting_since.is_some());
        assert!(app.queue().contains(&i), "{key}");
        // Polled again, it's the same wait: no second bell.
        app.bell = false;
        app.poll_status();
        assert_eq!(app.tickets[i].status.state, AgentState::Needs);
        assert!(!app.bell);
        settle(&mut app);
    }
    assert_eq!(
        *shown.lock().unwrap(),
        ["ENG-53 needs you: a question", "ENG-61 needs you: a question"]
    );
}

#[test]
fn an_answered_trust_question_leaves_the_session_idle() {
    let mut app = acme_app();
    lay_out(&mut app, 160, 40);
    let i = starts_showing(&mut app, "ENG-53", CLAUDE_TRUST);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Needs);
    // Trusted: Claude goes on to its input, and no hook has fired yet.
    shows(&app, "ENG-53", SCREEN);
    app.poll_status();
    let status = &app.tickets[i].status;
    assert_eq!((status.state, status.message.as_str()), (AgentState::Idle, ""));
    assert!(!app.queue().contains(&i));
    // Declined: the CLI exits.
    let i = starts_showing(&mut app, "ENG-52", CLAUDE_TRUST);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Needs);
    app.tickets[i].session.as_mut().unwrap().exit(0);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Exited);
}

#[test]
fn once_a_hook_fires_the_screen_is_not_read_for_the_trust_question() {
    let mut app = acme_app();
    lay_out(&mut app, 160, 40);
    let i = starts_showing(&mut app, "ENG-53", SCREEN);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Idle);
    // SessionStart: the hooks report the session from here on, whatever its screen shows.
    let rec = crate::hook::status_record(
        crate::status_file::HookState::Idle,
        Some("sid-53"),
        None,
        "",
        1,
    );
    let path = store::status_file("/src/acme".as_ref(), "ENG-53");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, rec.to_string()).unwrap();
    app.poll_status();
    shows(&app, "ENG-53", CLAUDE_TRUST);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Idle);
    // A hook also settles a question it shows as waiting.
    let i = starts_showing(&mut app, "ENG-52", CLAUDE_TRUST);
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Needs);
    let path = store::status_file("/src/acme".as_ref(), "ENG-52");
    std::fs::write(&path, rec.to_string()).unwrap();
    app.poll_status();
    let status = &app.tickets[i].status;
    assert_eq!((status.state, status.message.as_str()), (AgentState::Idle, ""));
}

// ---- the account's usage limits (`limits`, `App::poll_status`) ----------------------------------

/// A reading of the week's limit, confirmed `ago` seconds ago and resetting in two days and a
/// half: saved as the latest of `key`'s session, as its status line or its hooks save it.
fn reads(app: &App, key: &str, cli: Cli, used: f64, ago: i64) {
    let now = crate::util::now();
    let week = limits::Window { minutes: 10080, resets_at: Some(now + 216_000), used };
    let reading = limits::Reading {
        at: now - ago,
        cli: cli.label().into(),
        windows: vec![week],
        ..Default::default()
    };
    let t = &app.tickets[index(app, key)].t;
    limits::save(&store::status_file(&t.repo, &t.key), reading).unwrap();
}

/// The footer's limits, with all the room they could want.
fn limits_line(app: &App) -> Option<String> {
    app.limits.line(crate::util::now(), 200, None)
}

#[test]
fn the_newest_reading_of_the_usage_limits_shows_whichever_session_saved_it() {
    let mut app = acme_app();
    app.poll_status();
    assert_eq!(limits_line(&app), None);

    reads(&app, "ENG-52", Cli::Claude, 24.0, 30);
    app.dirty.store(false, Ordering::Relaxed);
    app.poll_status();
    assert!(app.dirty.load(Ordering::Relaxed), "the footer changes outside a key");
    assert_eq!(limits_line(&app).unwrap(), "Claude: 24%");
    // Another session's reading is of the same account: the newer one stands, whichever file
    // is read later.
    reads(&app, "ENG-53", Cli::Claude, 23.0, 600);
    app.dirty.store(false, Ordering::Relaxed);
    app.poll_status();
    assert_eq!(limits_line(&app).unwrap(), "Claude: 24%");
    assert!(!app.dirty.load(Ordering::Relaxed), "an older reading changes nothing on screen");
    reads(&app, "ENG-70", Cli::Claude, 25.0, 5);
    app.poll_status();
    assert_eq!(limits_line(&app).unwrap(), "Claude: 25%");
    // A file read once isn't read again until it's written again: a newer reading put in its
    // place with the old time on the file isn't seen.
    let t = &app.tickets[index(&app, "ENG-70")].t;
    let file = limits::file(&store::status_file(&t.repo, &t.key));
    let stamp = std::fs::metadata(&file).unwrap().modified().unwrap();
    reads(&app, "ENG-70", Cli::Claude, 26.0, 1);
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(stamp).unwrap();
    app.dirty.store(false, Ordering::Relaxed);
    app.poll_status();
    assert!(!app.dirty.load(Ordering::Relaxed));
    assert_eq!(limits_line(&app).unwrap(), "Claude: 25%");

    // Codex's sessions read their own account's.
    reads(&app, "ENG-61", Cli::Codex, 5.0, 3600);
    app.poll_status();
    assert_eq!(limits_line(&app).unwrap(), "Claude: 25% · Codex: 5% (1h ago)");
}

/// A Codex rollout file's limits line, written `ago` seconds ago, of a week `used` percent used
/// and resetting at `resets_at`.
fn rollout_limits(ago: i64, used: f64, resets_at: i64) -> String {
    let line = serde_json::json!({ "timestamp": crate::app::test_support::iso(ago), "type": "event_msg", "payload": {
        "type": "token_count", "info": null, "rate_limits": { "limit_id": "codex",
            "primary": { "used_percent": used, "window_minutes": 10080, "resets_at": resets_at },
            "secondary": null } } });
    format!("{line}\n")
}

#[test]
fn a_resumed_codex_session_shows_its_last_reading_before_its_first_turn() {
    let mut app = acme_app();
    let i = index(&app, "ENG-61");
    let path = Cli::Codex.leave_transcript("sid-61");
    reads(&app, "ENG-52", Cli::Claude, 28.0, 30);
    app.poll_status();
    let now = crate::util::now();
    let line = |app: &App| app.limits.line(now, 200, Some(Cli::Codex)).unwrap();
    assert_eq!(line(&app), "Claude: 28% · Codex: no reading yet");
    // Its last reading is from a week that has since reset: still none.
    std::fs::write(&path, rollout_limits(3 * 86400, 1.0, now - 60)).unwrap();
    app.read_limits(i, "sid-61".into());
    settle(&mut app);
    assert_eq!(line(&app), "Claude: 28% · Codex: no reading yet");
    // One of this week, two days old: it shows, with its age, and is saved as a hook's is.
    std::fs::write(&path, rollout_limits(2 * 86400, 1.0, now + 3600)).unwrap();
    app.read_limits(i, "sid-61".into());
    settle(&mut app);
    assert_eq!(line(&app), "Claude: 28% · Codex: 1% (2d ago)");
    let t = &app.tickets[i].t;
    let saved = limits::read(&limits::file(&store::status_file(&t.repo, &t.key))).unwrap();
    assert_eq!((saved.cli.as_str(), saved.at), ("Codex", now - 2 * 86400));
}

#[test]
fn a_closed_tickets_reading_still_counts() {
    let mut app = acme_app();
    reads(&app, "ENG-53", Cli::Claude, 60.0, 2400);
    reads(&app, "ENG-52", Cli::Claude, 80.0, 30);
    app.poll_status();
    assert_eq!(limits_line(&app).unwrap(), "Claude: 80%");
    let t = app.tickets[index(&app, "ENG-52")].t.clone();
    let file = limits::file(&store::status_file(&t.repo, &t.key));
    // A start of the session, or of taskman, clears the status file and keeps the reading.
    remove_status_at(&store::status_file(&t.repo, &t.key));
    assert!(file.exists());
    // Closed: its files go and its ticket leaves the list, and the line stays at 80%, as use
    // only grows within a window.
    remove_status_files(&t);
    assert!(!file.exists());
    let i = index(&app, "ENG-52");
    app.tickets.remove(i);
    app.dirty.store(false, Ordering::Relaxed);
    app.poll_status();
    assert!(!app.dirty.load(Ordering::Relaxed));
    assert_eq!(limits_line(&app).unwrap(), "Claude: 80%");
    // The only other session's ticket closed too: still there.
    let i = index(&app, "ENG-53");
    app.tickets.remove(i);
    app.poll_status();
    assert_eq!(limits_line(&app).unwrap(), "Claude: 80%");
}

#[test]
fn two_projects_tickets_with_one_key_have_a_reading_each() {
    // ENG-52 in acme, and an ENG-52 in notes, after it in the list.
    let mut saved = crate::app::test_support::acme();
    let other: store::Ticket = serde_json::from_value(serde_json::json!({
        "key": "ENG-52", "repo": "/src/notes", "cwd": "/src/notes" }))
    .unwrap();
    saved.tickets.push(other);
    let mut app = crate::app::test_support::offline(saved);
    let now = crate::util::now();
    let save = |repo: &str, used: f64, ago: i64| {
        let week = limits::Window { minutes: 10080, resets_at: Some(now + 216_000), used };
        let reading = limits::Reading {
            at: now - ago,
            cli: "Claude".into(),
            windows: vec![week],
            ..Default::default()
        };
        let status = store::status_file(std::path::Path::new(repo), "ENG-52");
        limits::save(&status, reading).unwrap();
    };
    save("/src/acme", 80.0, 30);
    save("/src/notes", 60.0, 2400);
    app.poll_status();
    assert_eq!(limits_line(&app).unwrap(), "Claude: 80%");
}
