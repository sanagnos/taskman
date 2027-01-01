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

// ---- a permission prompt that outlasts its turn (`hook::still_asked`) -----------------------------

/// A turn's end beside a subagent's prompt writes the prompt again, with the time on its record:
/// still "needs you" while it waits, with no second bell, and once a key answered it, the end it
/// is, however many turns end before the command does. Claude's reminder moved that time on.
#[test]
fn a_turns_end_brings_no_answered_prompt_back() {
    for answered in [false, true] {
        let mut app = acme_app();
        lay_out(&mut app, 160, 40);
        attach(&mut app, "ENG-53", SCREEN);
        let i = index(&app, "ENG-53");
        app.tickets[i].status.state = AgentState::Working;
        asks_approval_at(&mut app, "ENG-53", 100, false);
        asks_approval_at(&mut app, "ENG-53", 106, false);
        assert_eq!(app.tickets[i].status.state, AgentState::Needs);
        app.bell = false;
        if answered {
            app.tickets[i].status.key(Cli::Claude, &key(KeyCode::Enter), || 0);
            assert_eq!(app.tickets[i].status.state, AgentState::Working);
        }
        let want = if answered { AgentState::Done } else { AgentState::Needs };
        for _ in 0..2 {
            asks_approval_at(&mut app, "ENG-53", 106, true);
            assert_eq!((app.tickets[i].status.state, app.bell), (want, false), "{answered}");
        }
        // The same command asked for again, however soon.
        asks_approval_at(&mut app, "ENG-53", 106, false);
        assert_eq!(app.tickets[i].status.state, AgentState::Needs);
    }
}

/// `taskman status` reads the hooks' record, which no hook changes as a prompt is answered: what
/// the sidebar shows instead goes beside it while the two differ.
#[test]
fn an_answered_prompt_is_noted_for_taskman_status() {
    let mut app = acme_app();
    lay_out(&mut app, 160, 40);
    attach(&mut app, "ENG-53", SCREEN);
    let i = index(&app, "ENG-53");
    app.tickets[i].status.state = AgentState::Working;
    let shown = crate::status_file::shown(&store::status_file("/src/acme".as_ref(), "ENG-53"));
    let said = || std::fs::read_to_string(&shown).ok();
    asks_approval(&mut app, "ENG-53");
    assert_eq!(said(), None);
    app.tickets[i].status.key(Cli::Claude, &key(KeyCode::Enter), || 0);
    app.poll_status();
    assert_eq!(said().as_deref(), Some("working"));
    // A turn's end writes the prompt's record again: noted for that one too.
    let path = store::status_file("/src/acme".as_ref(), "ENG-53");
    asks_approval_at(&mut app, "ENG-53", 1, true);
    assert_eq!(crate::status_file::shown_instead(&path), Some(crate::status_file::HookState::Done));
    asks_approval_at(&mut app, "ENG-53", 1, true);
    assert_eq!(crate::status_file::shown_instead(&path), Some(crate::status_file::HookState::Done));
    // The prompt still waits after all.
    app.tickets[i].status.state = AgentState::Needs;
    app.poll_status();
    assert_eq!(said(), None);
    // It ended, or a new start's status files are cleared.
    std::fs::write(&shown, "working").unwrap();
    remove_status_at(&store::status_file("/src/acme".as_ref(), "ENG-53"));
    assert_eq!(said(), None);
}

// ---- an approval Codex's reviewer may answer (`Status::review`) ---------------------------------

/// Writes the record Codex's PermissionRequest hook writes for `key`, and polls it.
fn asks_approval(app: &mut App, key: &str) {
    asks_approval_at(app, key, 1, false);
}

/// `asks_approval`, with `ts` the record's time, and `turn_over` as a turn's end writes it again.
fn asks_approval_at(app: &mut App, key: &str, ts: i64, turn_over: bool) {
    let mut rec = crate::hook::status_record(
        crate::status_file::HookState::Needs,
        Some("sid-1"),
        None,
        "Run the tests",
        ts,
    );
    rec.reason = Some(crate::status_file::Reason::Permission);
    rec.beside = turn_over.then_some(crate::status_file::HookState::Done);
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
fn an_approval_codex_gives_without_a_sign_neither_rings_nor_notifies() {
    let mut app = acme_app();
    let shown = notifications(&mut app);
    app.focused = Some(false);
    lay_out(&mut app, 160, 40);
    // Approved at once, or a subagent's: no reviewer's line, and the command runs on.
    attach(&mut app, "ENG-61", "• Working (5s • esc to interrupt)\n");
    asks_approval(&mut app, "ENG-61");
    let i = index(&app, "ENG-61");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    app.poll_status();
    assert_eq!(app.tickets[i].status.state, AgentState::Working);
    assert!(!app.bell && shown.lock().unwrap().is_empty() && app.notify_out.is_empty());
}

/// Writes the record another tool's hook writes as it ends, and polls it.
fn another_tool_ends(app: &mut App, key: &str) {
    let working = crate::status_file::HookState::Working;
    let rec = crate::hook::status_record(working, Some("sid-1"), None, "", 2);
    std::fs::write(store::status_file("/src/acme".as_ref(), key), rec.to_string()).unwrap();
    let i = index(app, key);
    app.tickets[i].status.mtime = None;
    app.poll_status();
}

const CODEX_WORKING: &str = "• Working (9s • esc to interrupt)\n";

#[test]
fn a_question_codex_asks_late_is_a_permission_prompt_whatever_came_before_it() {
    let form = "  Field 1/1\n  Allow this request?\n  › 1. Allow\n\n  enter to submit | esc to\n  cancel\n";
    let thread = "  ! Approval needed in Robie\n    /subagents to review requests\n\n› Ask\n";
    let path = store::status_file("/src/acme".as_ref(), "ENG-61");
    for question in [CODEX_PROMPT, form, thread] {
        let mut app = acme_app();
        let shown = notifications(&mut app);
        app.focused = Some(false);
        lay_out(&mut app, 160, 40);
        attach(&mut app, "ENG-61", REVIEWING);
        asks_approval(&mut app, "ENG-61");
        let i = index(&app, "ENG-61");
        // Another tool ends while the request is under review.
        shows(&app, "ENG-61", CODEX_WORKING);
        another_tool_ends(&mut app, "ENG-61");
        assert_eq!((app.tickets[i].status.state, app.bell), (AgentState::Working, false));
        shows(&app, "ENG-61", question);
        app.poll_status();
        assert_eq!(app.tickets[i].status.state, AgentState::Needs, "{question}");
        assert_eq!(app.tickets[i].status.message, "Run the tests");
        settle(&mut app);
        assert_eq!(*shown.lock().unwrap(), ["ENG-61 needs you: a permission prompt"]);
        let says = || crate::status_file::shown_instead(&path);
        assert_eq!(says(), Some(crate::status_file::HookState::Needs));
        // The key that answers it does, though the last hook said working.
        app.tickets[i].status.key(Cli::Codex, &key(KeyCode::Char('y')), || 0);
        shows(&app, "ENG-61", CODEX_WORKING);
        app.poll_status();
        assert_eq!(app.tickets[i].status.state, AgentState::Working);
        assert_eq!(says(), Some(crate::status_file::HookState::Working));
    }
}

#[test]
fn another_tools_hook_leaves_codexs_open_question_open() {
    let mut app = acme_app();
    let shown = notifications(&mut app);
    app.focused = Some(false);
    lay_out(&mut app, 160, 40);
    attach(&mut app, "ENG-61", CODEX_PROMPT);
    asks_approval(&mut app, "ENG-61");
    settle(&mut app);
    let i = index(&app, "ENG-61");
    let since = app.tickets[i].status.waiting_since;
    app.bell = false;
    // Another tool ends, and another request comes, while the question waits: no news.
    let path = store::status_file("/src/acme".as_ref(), "ENG-61");
    for _ in 0..2 {
        another_tool_ends(&mut app, "ENG-61");
        let s = &app.tickets[i].status;
        assert_eq!((s.state, s.permission, s.waiting_since), (AgentState::Needs, true, since));
        let says = crate::status_file::shown_instead(&path);
        assert_eq!(says, Some(crate::status_file::HookState::Needs));
        asks_approval_at(&mut app, "ENG-61", 3, false);
        assert_eq!(app.tickets[i].status.state, AgentState::Needs);
    }
    assert!(!app.bell);
    assert_eq!(shown.lock().unwrap().len(), 1);
    // Answered with a key taskman doesn't know: the question is gone, so the hook is believed.
    shows(&app, "ENG-61", CODEX_WORKING);
    another_tool_ends(&mut app, "ENG-61");
    assert_eq!(app.tickets[i].status.state, AgentState::Working);
    // The next question rings again.
    asks_approval_at(&mut app, "ENG-61", 4, false);
    shows(&app, "ENG-61", CODEX_PROMPT);
    app.poll_status();
    assert!(app.bell && app.tickets[i].status.state == AgentState::Needs);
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
fn an_outside_codex_approval_needs_you_after_a_moment() {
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
    app.tickets[i].status.started(false);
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

// ---- what Claude sessions cost, against a cap (`spend`, `App::estimate`) ------------------------

/// The record of what `key`'s session cost.
fn spend_record(app: &App, key: &str) -> std::path::PathBuf {
    let t = &app.tickets[index(app, key)].t;
    crate::spend::file(&store::status_file(&t.repo, &t.key))
}

/// The status line saves the limits and then the cost, and may do both between the poll's two
/// looks at a session's records. The cost is looked at first, so limits saved by then are found
/// in the same poll: a cost with no limits is what a login that reports none looks like
/// (`App::limit_unit`), and mustn't show for one poll, the cap in dollars in force with it. Here
/// the cost's record is a named pipe, which holds the poll at its read until the test has saved
/// the limits and then written the record: both land between the two looks. The pipe is read
/// once: by then a file is in its place, so a poll that came to open the record twice would read
/// that, where a pipe with nobody to write to it would hold the whole test run for good.
#[test]
fn limits_saved_while_the_cost_is_read_are_seen_in_the_same_poll() {
    use std::io::Write as _;
    let mut app = acme_app();
    cap(&mut app, 500.0);
    app.cost_seen = false;
    // A record that says a response cost something, as the status line writes it.
    let elsewhere = store::state_dir().join("elsewhere/ENG-52.json");
    std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    for dollars in [0.0, 150.0] {
        let cost = crate::spend::micros(dollars).unwrap();
        crate::spend::save(&elsewhere, "41-1", "conversation", cost, crate::util::now()).unwrap();
    }
    let file = crate::spend::file(&elsewhere);
    let text = std::fs::read(&file).unwrap();
    let record = spend_record(&app, "ENG-52");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let c = std::ffi::CString::new(record.to_str().unwrap()).unwrap();
    // SAFETY: `c` is a path as a C string that lives through the call.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let t = &app.tickets[index(&app, "ENG-52")].t;
    let status = store::status_file(&t.repo, &t.key);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Opened once the poll has opened the pipe to read it: after its look at the cost began.
        let mut pipe = std::fs::File::options().write(true).open(&record).unwrap();
        let now = crate::util::now();
        let week =
            crate::limits::Window { minutes: 10080, resets_at: Some(now + 217_800), used: 40.0 };
        let reading = crate::limits::Reading {
            at: now,
            cli: "Claude".into(),
            windows: vec![week],
            ..Default::default()
        };
        crate::limits::save(&status, reading).unwrap();
        // Before the pipe is written and closed, which lets the poll go on: the reader keeps
        // the pipe it opened, and the next to open the record finds the file.
        std::fs::rename(&file, &record).unwrap();
        pipe.write_all(&text).unwrap();
        drop(pipe);
        let _ = tx.send(());
    });
    app.poll_status();
    let written = rx.recv_timeout(std::time::Duration::from_secs(10));
    assert!(written.is_ok(), "the poll never read the cost's record");
    assert!(app.cost_seen, "the cost wasn't read");
    assert!(app.limits.reported(Cli::Claude), "the limits were looked at before the cost");
    assert_eq!(app.limit_unit(Cli::Claude), crate::app::limit::Unit::Percent);
    assert_eq!(usage(&app).unwrap(), "Claude: 40%");
}

#[test]
fn the_months_spend_shows_against_a_cap_where_the_login_reports_no_limits() {
    let mut app = acme_app();
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 150.0);
    app.poll_status();
    // With no cap nothing shows, as before; the cost is counted all the same.
    assert_eq!(usage(&app), None);
    cap(&mut app, 500.0);
    assert_eq!(usage(&app).unwrap(), "Claude: ~30%");
    // Another session's cost adds to it, and the footer is drawn again for it.
    costs(&app, "ENG-70", "41-2", 0.0);
    costs(&app, "ENG-70", "41-2", 65.0);
    app.dirty.store(false, Ordering::Relaxed);
    app.poll_status();
    assert!(app.dirty.load(Ordering::Relaxed), "the footer changes outside a key");
    assert_eq!(usage(&app).unwrap(), "Claude: ~43%");
    // A record read again counts nothing twice.
    let record = spend_record(&app, "ENG-70");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options().write(true).open(&record).unwrap().set_modified(later).unwrap();
    app.dirty.store(false, Ordering::Relaxed);
    app.poll_status();
    assert!(!app.dirty.load(Ordering::Relaxed));
    assert_eq!(usage(&app).unwrap(), "Claude: ~43%");
    // The session started again and resumed its conversation: Claude Code restores the cost it
    // had, which isn't spent again. Only what it adds from there counts.
    costs(&app, "ENG-52", "41-3", 150.0);
    app.poll_status();
    assert_eq!(usage(&app).unwrap(), "Claude: ~43%");
    costs(&app, "ENG-52", "41-3", 185.0);
    app.poll_status();
    assert_eq!(usage(&app).unwrap(), "Claude: ~50%");
    // Killed and started again, its cost came back at zero: what it had spent stays counted.
    costs(&app, "ENG-52", "41-4", 0.0);
    costs(&app, "ENG-52", "41-4", 25.0);
    app.poll_status();
    assert_eq!(usage(&app).unwrap(), "Claude: ~55%");
    // Near the cap, when it resets shows.
    costs(&app, "ENG-70", "41-2", 245.0);
    app.poll_status();
    let near = usage(&app).unwrap();
    assert!(near.starts_with("Claude: ~91% (resets in 1") && near.ends_with(')'), "{near}");
    // A Codex session selected: the estimate is Claude's, and Codex has no reading.
    app.sel = index(&app, "ENG-61");
    assert!(usage(&app).unwrap().ends_with(" · Codex: no reading yet"));
    // The reset is the day set, at a local midnight: two weeks off.
    let now = crate::util::now();
    let resets = app.estimate(now).unwrap().resets_at;
    let (_, _, day) = crate::spend::local_date(resets).unwrap();
    assert_eq!(day, u32::from(app.config.cap_day()));
    assert!((13 * 86_400..=15 * 86_400).contains(&(resets - now)), "{}", resets - now);
    // Another day, another reset.
    app.config.set_cap_day(crate::spend::day_away(now + 86_400));
    let later = crate::spend::local_date(app.estimate(now).unwrap().resets_at).unwrap();
    assert_eq!(later.2, u32::from(app.config.cap_day()));
    // A login that reports limits shows those, cap or no cap.
    reads(&app, "ENG-52", Cli::Claude, 24.0, 30);
    app.poll_status();
    assert_eq!(usage(&app).unwrap(), "Claude: 24% · Codex: no reading yet");
}

/// The ledger is saved when it changes, at most once a minute, and at quit: a session's record
/// isn't the only copy of what it cost for long.
#[test]
fn the_ledger_is_saved_when_it_changes_and_at_quit() {
    let saved_amount = || -> u64 {
        let text = spend_file();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        let counters = v["counters"].as_object().cloned().unwrap_or_default();
        counters.values().filter_map(|c| c["marks"].as_array()?.last()?[1].as_u64()).sum()
    };
    let mut app = acme_app();
    app.poll_status();
    assert_eq!(spend_file(), "", "nothing to save");
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 100.0);
    app.poll_status();
    assert_eq!(saved_amount(), 100_000_000);
    // Within the minute, a change waits.
    costs(&app, "ENG-52", "41-1", 120.0);
    app.poll_status();
    assert_eq!(saved_amount(), 100_000_000);
    // A minute on, it's saved.
    a_minute_on(&mut app);
    app.poll_status();
    assert_eq!(saved_amount(), 120_000_000);
    // A record read again changes nothing, and isn't saved again.
    a_minute_on(&mut app);
    let before = std::fs::metadata(store::state_dir().join("spend.json")).unwrap().modified();
    let record = spend_record(&app, "ENG-52");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options().write(true).open(&record).unwrap().set_modified(later).unwrap();
    app.poll_status();
    let after = std::fs::metadata(store::state_dir().join("spend.json")).unwrap().modified();
    assert_eq!(after.unwrap(), before.unwrap());
    // At quit, whatever the time since the last.
    app.spend_tried = Some(std::time::Instant::now());
    costs(&app, "ENG-52", "41-1", 150.0);
    app.poll_status();
    assert_eq!(saved_amount(), 120_000_000);
    app.request_quit();
    assert_eq!(saved_amount(), 150_000_000);
}

#[test]
fn a_closed_tickets_cost_stays_counted_and_is_saved_before_its_record_goes() {
    let (mut app, _) = at_eng_52();
    cap(&mut app, 500.0);
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 80.0);
    app.poll_status();
    assert_eq!(usage(&app).unwrap(), "Claude: ~16%");
    // More since the poll last read it: closing reads the record itself.
    costs(&app, "ENG-52", "41-1", 100.0);
    let record = spend_record(&app, "ENG-52");
    prefix(&mut app, KeyCode::Char('x'));
    app.on_key(key(KeyCode::Enter));
    assert!(!app.tickets.iter().any(|tv| tv.t.key == "ENG-52"));
    assert!(!record.exists());
    assert_eq!(usage(&app).unwrap(), "Claude: ~20%");
    // Its session's last status line run, as it stopped, wrote the record again after that.
    crate::spend::save(
        &record.with_extension("json"),
        "41-1",
        "conversation",
        110_000_000,
        crate::util::now(),
    )
    .unwrap();
    // A taskman started after it reads the saved ledger, and the record no ticket owns.
    let mut next = crate::app::test_support::offline(saved());
    cap(&mut next, 500.0);
    assert_eq!(usage(&next).unwrap(), "Claude: ~0%");
    next.load_spend();
    assert_eq!(usage(&next).unwrap(), "Claude: ~22%");
    assert!(!record.exists(), "merged, saved and removed");
    // And the one after that has it from the saved ledger alone.
    let mut third = crate::app::test_support::offline(saved());
    cap(&mut third, 500.0);
    third.load_spend();
    assert_eq!(usage(&third).unwrap(), "Claude: ~22%");
    // Every other session's record is still its own, and read by the poll; a start leaves it.
    costs(&third, "ENG-70", "41-2", 0.0);
    costs(&third, "ENG-70", "41-2", 40.0);
    third.poll_status();
    assert_eq!(usage(&third).unwrap(), "Claude: ~30%");
    third.load_spend();
    assert!(spend_record(&third, "ENG-70").exists());
    assert_eq!(usage(&third).unwrap(), "Claude: ~30%");
}

#[test]
fn a_saved_ledger_this_build_cannot_read_is_said_and_never_written_over() {
    let path = store::state_dir().join("spend.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let newer = r#"{"format":2,"counters":{"later":"shape"}}"#;
    std::fs::write(&path, newer).unwrap();
    let (mut app, _) = at_eng_52();
    cap(&mut app, 500.0);
    app.load_spend();
    let said = toast(&app).unwrap().to_string();
    assert!(said.starts_with("Couldn't read ") && said.contains("spend.json"), "{said}");
    assert!(said.contains("format 2"), "{said}");
    // The sessions' records still count.
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 100.0);
    app.poll_status();
    assert_eq!(usage(&app).unwrap(), "Claude: ~20%");
    // A ticket closed meanwhile keeps its record, for the taskman that can save it.
    let record = spend_record(&app, "ENG-52");
    prefix(&mut app, KeyCode::Char('x'));
    app.on_key(key(KeyCode::Enter));
    assert!(!app.tickets.iter().any(|tv| tv.t.key == "ENG-52"));
    assert!(record.exists());
    assert_eq!(spend_file(), newer);
    assert_eq!(usage(&app).unwrap(), "Claude: ~20%");
    // Said once, at the start: closing didn't say it again.
    assert!(!toast(&app).is_some_and(|t| t.contains("spend.json")), "{:?}", toast(&app));
    // That taskman finds it at its start, as a record no ticket owns.
    std::fs::remove_file(&path).unwrap();
    let mut next = crate::app::test_support::offline(saved());
    cap(&mut next, 500.0);
    next.load_spend();
    assert_eq!(usage(&next).unwrap(), "Claude: ~20%");
    assert!(!record.exists());
    assert!(spend_file().contains(r#""format":1"#));
}

#[test]
fn a_ledger_that_cannot_be_saved_leaves_a_closed_tickets_record_where_it_is() {
    let (mut app, _) = at_eng_52();
    cap(&mut app, 500.0);
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 100.0);
    let record = spend_record(&app, "ENG-52");
    // A folder where the ledger goes: it can't be written.
    let path = store::state_dir().join("spend.json");
    std::fs::create_dir_all(path.join("in-the-way")).unwrap();
    prefix(&mut app, KeyCode::Char('x'));
    app.on_key(key(KeyCode::Enter));
    // The ticket closes all the same, its cost counted, and the toast says what wasn't saved.
    assert!(!app.tickets.iter().any(|tv| tv.t.key == "ENG-52"));
    assert_eq!(usage(&app).unwrap(), "Claude: ~20%");
    let said = toast(&app).unwrap().to_string();
    assert!(said.starts_with("Couldn't save ") && said.contains("spend.json"), "{said}");
    assert!(said.ends_with("; taskman tries again each minute"), "{said}");
    assert!(record.exists(), "the record stays until the ledger has it");
    // Said once: gone, it doesn't come back, and a try that fails again says nothing.
    app.toast = None;
    app.expire_toast();
    assert_eq!(toast(&app), None);
    a_minute_on(&mut app);
    app.poll_status();
    assert_eq!(toast(&app), None);
    assert!(record.exists());
    // Its session, still stopping, wrote its record again meanwhile: $10 more.
    let status = record.with_extension("json");
    crate::spend::save(&status, "41-1", "conversation", 110_000_000, crate::util::now()).unwrap();
    // Once it can be, the next try saves the ledger, the record read again first, and the
    // record goes.
    std::fs::remove_dir_all(&path).unwrap();
    a_minute_on(&mut app);
    app.poll_status();
    assert_eq!(toast(&app), None);
    assert!(!record.exists() && spend_file().contains(r#""counters""#));
    assert_eq!(usage(&app).unwrap(), "Claude: ~22%");
    let mut reread = crate::app::test_support::offline(saved());
    cap(&mut reread, 500.0);
    reread.load_spend();
    assert_eq!(usage(&reread).unwrap(), "Claude: ~22%");
    // Had taskman quit first, the next start would have merged the record, saved and removed it.
    costs(&app, "ENG-70", "41-2", 0.0);
    costs(&app, "ENG-70", "41-2", 10.0);
    let stray = spend_record(&app, "ENG-70").with_file_name("ENG-99.spend");
    std::fs::rename(spend_record(&app, "ENG-70"), &stray).unwrap();
    let mut next = crate::app::test_support::offline(saved());
    cap(&mut next, 500.0);
    next.load_spend();
    assert_eq!(usage(&next).unwrap(), "Claude: ~24%");
    assert!(!stray.exists());
}

/// What a run ended part-way through a write left beside the status files goes at the next start;
/// a write that may be under way now stays.
#[test]
fn a_start_clears_old_temporary_files_beside_the_status_files() {
    let (mut app, _) = at_eng_52();
    let status = store::status_file(std::path::Path::new("/src/acme"), "ENG-52");
    std::fs::create_dir_all(status.parent().unwrap()).unwrap();
    let (old, new) = (status.with_extension("4242-0.tmp"), status.with_extension("4243-0.tmp"));
    for file in [&old, &new] {
        std::fs::write(file, "{").unwrap();
    }
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&old).unwrap().set_modified(hour_ago).unwrap();
    app.load_spend();
    assert!(!old.exists() && new.exists());
    // A record a status line set aside is said at the start, by its path.
    std::fs::write(crate::spend::aside(&status), "{").unwrap();
    app.load_spend();
    let said = toast(&app).unwrap().to_string();
    assert!(said.contains("ENG-52.spend-unreadable couldn't be read"), "{said}");
    assert!(said.ends_with("isn't counted in the spend estimate; remove it once you've looked"));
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
