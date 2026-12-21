use super::*;
use crate::app::sleep::Scan;
use crate::store::Cli;
use crate::util;
use std::time::{Duration, Instant};

// ---- the usage limit the user set: what stops, and what doesn't start -----------------------

/// The toast as `cli` reaches its `limit`, which it names.
fn reached(cli: &str, limit: &str) -> String {
    format!(
        "{cli} limit reached ({limit}): sessions stop after their turn · Enter in one to carry on"
    )
}

/// Gives `key` a running session in `state`.
fn up(app: &mut App, key: &str, state: AgentState) {
    attach(app, key, SCREEN);
    let i = index(app, key);
    let tv = &mut app.tickets[i];
    (tv.status.state, tv.launch) = (state, Some("launch-1".into()));
}

fn runs(app: &App, key: &str) -> bool {
    let tv = &app.tickets[index(app, key)];
    tv.session.as_ref().is_some_and(|s| !s.exited()) && !tv.asleep
}

fn asleep(app: &App, key: &str) -> bool {
    let tv = &app.tickets[index(app, key)];
    tv.session.is_none() && tv.asleep
}

/// A reading of `cli`'s week at `used` percent, a minute old and resetting in two days, twelve
/// hours and a half (the middle of an hour, so "2d 12h" whenever the footer is read), merged as
/// the account's; then the look each tick takes at the limits. Within a week the greater percent
/// stands (`limits::Facts`), so a test's readings only rise.
fn week(app: &mut App, cli: Cli, used: f64) {
    read(app, cli, used);
    app.limit_tick(util::now());
}

/// The reading `week` merges, before any look at the limits.
fn read(app: &mut App, cli: Cli, used: f64) {
    let now = util::now();
    let week = crate::limits::Window { minutes: 10080, resets_at: Some(now + 217_800), used };
    let reading = crate::limits::Reading {
        at: now - 60,
        cli: cli.label().into(),
        windows: vec![week],
        ..Default::default()
    };
    app.limits.fold(&reading, now);
}

/// A tick's time `mins` after now, which is when a test's limit was reached.
fn in_mins(mins: u64) -> Instant {
    Instant::now() + Duration::from_secs(mins * 60)
}

/// Sets `cli`'s limit to `percent` of its week, None for no limit; then the look each tick takes.
fn limit(app: &mut App, cli: Cli, percent: Option<u8>) {
    cli.set_limit(&mut app.config, percent);
    app.limit_tick(util::now());
}

/// A tick's time by which every session attached so far has settled.
fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

/// What a hook of `key`'s session writes to its status file, for the start `up` gave it: `state`,
/// with the `background` tasks its CLI still runs. Then the poll that reads it.
fn reports(app: &mut App, key: &str, state: &str, background: Option<u32>) {
    let mut record = serde_json::json!({ "launch": "launch-1", "state": state, "ts": 1 });
    if let Some(tasks) = background {
        record["background"] = tasks.into();
    }
    let path = store::status_file("/src/acme".as_ref(), key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, record.to_string()).unwrap();
    // Two writes within the file system's clock tick share a time, which the poll takes for no
    // change.
    let i = index(app, key);
    app.tickets[i].status.mtime = None;
    app.poll_status();
}

/// A reading of `cli`'s week at `used` percent with no reset time, taken `ago` seconds ago; then
/// the look each tick takes at the limits.
fn bare_week(app: &mut App, cli: Cli, used: f64, ago: i64) {
    let now = util::now();
    let week = crate::limits::Window { minutes: 10080, resets_at: None, used };
    let reading = crate::limits::Reading {
        at: now - ago,
        cli: cli.label().into(),
        windows: vec![week],
        ..Default::default()
    };
    app.limits.fold(&reading, now);
    app.limit_tick(now);
}

/// At a CLI's limit every session of it stops once its turn has ended: tickets, agents and the
/// selected one, with both sleep settings off. A turn under way finishes first, a question waits
/// for its answer, and the other CLI's sessions run on.
#[test]
fn at_a_clis_limit_its_sessions_stop_after_their_turn() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    (app.config.sleep_after, app.config.max_awake) = (None, None);
    up(&mut app, "acme-lead", AgentState::Done);
    up(&mut app, "ENG-52", AgentState::Done);
    up(&mut app, "ENG-53", AgentState::Working);
    up(&mut app, "ENG-70", AgentState::Needs);
    up(&mut app, "ENG-61", AgentState::Idle);
    assert_eq!(selected(&app), "ENG-52");
    let all = ["acme-lead", "ENG-52", "ENG-53", "ENG-70", "ENG-61"];
    // Under the limit nothing stops, and nothing is said.
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 79.5);
    app.sleep_tick(later());
    assert!(all.iter().all(|key| runs(&app, key)));
    assert_eq!(toast(&app), None);
    assert_eq!(usage(&app).unwrap(), "Claude: 79.5%");
    // At it: said once, and marked on the footer's number with when to wait until.
    week(&mut app, Cli::Claude, 83.0);
    assert_eq!(toast(&app).unwrap(), reached("Claude", "80% of the week"));
    assert_eq!(usage(&app).unwrap(), "Claude: 83% (limit 80%, resets in 2d 12h)");
    app.sleep_tick(later());
    assert!(asleep(&app, "acme-lead"), "an agent stops too");
    assert!(asleep(&app, "ENG-52"), "the selected one stops too");
    assert!(runs(&app, "ENG-53"), "a turn under way finishes");
    assert!(runs(&app, "ENG-70"), "a question waits for its answer");
    assert!(runs(&app, "ENG-61"), "Codex's limit is its own");
    // `taskman status` is told, as for any sleeping session.
    let lead = &app.tickets[index(&app, "acme-lead")].t;
    assert!(super::super::ticket::asleep_marker(lead).exists());
    // The turn ends: it stops then.
    let i = index(&app, "ENG-53");
    app.tickets[i].status.state = AgentState::Done;
    app.sleep_tick(later());
    assert!(asleep(&app, "ENG-53") && runs(&app, "ENG-70") && runs(&app, "ENG-61"));
    // Said once for as long as it lasts.
    app.toast = None;
    app.limit_tick(util::now());
    assert_eq!(toast(&app), None);
}

/// A session stopped at the limit stays down when it's selected: its pane says why, and Enter
/// there starts it.
#[test]
fn a_session_stopped_at_the_limit_waits_for_enter() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "ENG-52", AgentState::Done);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    app.sleep_tick(later());
    assert!(asleep(&app, "ENG-52"));
    reaped(&mut app);
    // Selected, it isn't started: nothing asks for its claim. (Held by `taskman resume` here, so
    // a start that's tried shows as running elsewhere, and no CLI starts in the test.)
    let outside = held_outside("ENG-52");
    for _ in 0..3 {
        app.ensure_selected_session();
    }
    let tv = &app.tickets[app.sel];
    assert!(tv.asleep && tv.away.is_none(), "it started unasked");
    // What it last showed is still there to read, with the notice under it; and it isn't taken
    // for a session that ended.
    assert!(tv.last_screen.is_some() && !tv.ended());
    let pane = pane_text(&draw(&mut app, 80, 24));
    assert!(pane.contains("> Add the magic link sign-in"), "its last screen is gone:\n{pane}");
    assert!(pane.contains("Claude limit reached: 80% of the week"), "{pane}");
    let why = "ENG-52's session is stopped until Claude is under your limit again";
    assert!(pane.contains(why), "{pane}");
    assert!(pane.contains("Enter starts it anyway · the limit is in Settings"), "{pane}");
    assert!(!pane.contains("exited"), "{pane}");
    // Nor drawn as if live: no cursor in it.
    assert!(!pane.contains('█'), "{pane}");
    // Another key isn't the ask.
    app.on_key(key(KeyCode::Char('x')));
    app.ensure_selected_session();
    assert!(app.tickets[app.sel].asleep && app.tickets[app.sel].away.is_none());
    app.on_paste("a prompt");
    app.ensure_selected_session();
    assert!(app.tickets[app.sel].asleep && app.tickets[app.sel].away.is_none());
    // Enter is. The screen it went to sleep on goes as it starts.
    app.on_key(key(KeyCode::Enter));
    app.ensure_selected_session();
    let tv = &app.tickets[app.sel];
    assert!(!tv.asleep && tv.away == Some(Away::Outside), "no start was tried");
    assert!(tv.last_screen.is_none());
    drop(outside);
}

/// A ticket not started since taskman did has nothing to show, and nothing stopped it: at the
/// limit its pane says it waits.
#[test]
fn a_session_not_started_yet_waits_at_the_limit() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    let i = app.sel;
    app.tickets[i].status.state = AgentState::NotStarted;
    let pane = pane_text(&draw(&mut app, 80, 24));
    assert!(pane.contains("Claude limit reached: 80% of the week"), "{pane}");
    let why = "ENG-52's session waits until Claude is under your limit again.";
    assert!(pane.contains(why), "{pane}");
    assert!(pane.contains("Press Enter to start it anyway."), "{pane}");
}

/// Under the limit again, the session in front starts as a sleeping one does when it's selected,
/// and the others wait to be selected: nothing else starts by itself.
#[test]
fn under_the_limit_again_only_the_selected_session_starts() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "ENG-52", AgentState::Done);
    up(&mut app, "ENG-53", AgentState::Done);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    app.sleep_tick(later());
    assert!(asleep(&app, "ENG-52") && asleep(&app, "ENG-53"));
    reaped(&mut app);
    // Each held by `taskman resume` here, so a start that's tried shows as running elsewhere.
    let holds = [held_outside("ENG-52"), held_outside("ENG-53")];
    app.ensure_selected_session();
    assert_eq!(app.tickets[app.sel].away, None, "it started at the limit");
    limit(&mut app, Cli::Claude, Some(90));
    app.ensure_selected_session();
    let (front, other) = (index(&app, "ENG-52"), index(&app, "ENG-53"));
    assert_eq!(app.tickets[front].away, Some(Away::Outside), "no start was tried");
    assert!(
        app.tickets[other].asleep && app.tickets[other].away.is_none(),
        "it started unselected"
    );
    drop(holds);
}

/// The session the user types into at the limit isn't taken from them: it stays up until usage is
/// under the limit again. Typing before the limit was reached is no such ask, so a machine left
/// to itself stops whatever is selected.
#[test]
fn a_session_the_user_types_into_at_the_limit_stays_up() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "ENG-52", AgentState::Done);
    up(&mut app, "ENG-53", AgentState::Done);
    // Before the limit: a prompt typed and sent asks for nothing.
    app.on_key(key(KeyCode::Char('a')));
    app.on_key(key(KeyCode::Enter));
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    // At it, any key into it is the ask.
    app.on_key(key(KeyCode::Up));
    app.sleep_tick(later());
    assert!(runs(&app, "ENG-52") && asleep(&app, "ENG-53"));
    // Its next turns end, and it's still there.
    app.sleep_tick(later() + Duration::from_secs(600));
    assert!(runs(&app, "ENG-52"));
    // Under the limit again, said once: the ask was for that time at the limit.
    limit(&mut app, Cli::Claude, Some(90));
    assert_eq!(
        toast(&app),
        Some("Claude is under its limit again · stopped sessions start when selected")
    );
    assert!(runs(&app, "ENG-52") && asleep(&app, "ENG-53"), "nothing restarts by itself");
    app.toast = None;
    app.limit_tick(util::now());
    assert_eq!(toast(&app), None);
    // Reached again with nobody at the keys: it stops with the rest.
    limit(&mut app, Cli::Claude, Some(80));
    assert_eq!(toast(&app).unwrap(), reached("Claude", "80% of the week"));
    app.sleep_tick(later());
    assert!(asleep(&app, "ENG-52"));

    // A paste into a running session is typing too.
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "ENG-52", AgentState::Done);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    app.on_paste("a prompt");
    app.sleep_tick(later());
    assert!(runs(&app, "ENG-52"));
    // Text typed before the limit and left unsent is no ask either: the session stops, and
    // its last screen, the prompt with it, stays to be read.
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "ENG-52", AgentState::Done);
    type_text(&mut app, "refactor the");
    app.on_paste(" token table");
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    app.sleep_tick(later());
    assert!(asleep(&app, "ENG-52"));
    assert!(pane_text(&draw(&mut app, 80, 24)).contains("> Add the magic link sign-in"));
}

/// A turn that ends with tasks still running in its CLI (subagents, which have no process under
/// it) isn't over: the session stays up at the limit until a turn ends with none left, whatever
/// its hooks report meanwhile. The subagent's own tool calls show it working and the reminder that
/// it waits for input shows it done, each record repeating the count.
#[test]
fn tasks_still_running_in_the_cli_keep_a_session_up_at_the_limit() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    (app.config.sleep_after, app.config.max_awake) = (None, None);
    up(&mut app, "acme-lead", AgentState::Working);
    up(&mut app, "ENG-53", AgentState::Working);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    // The agent's turn ends with three subagents running; ENG-53's with nothing.
    reports(&mut app, "acme-lead", "done", Some(3));
    reports(&mut app, "ENG-53", "done", None);
    app.sleep_tick(later());
    assert!(runs(&app, "acme-lead"), "stopped under its subagents");
    assert!(asleep(&app, "ENG-53"));
    // A subagent calls a tool, then the session is reminded that it waits for input: done
    // again, with its subagents still at work.
    reports(&mut app, "acme-lead", "working", Some(3));
    reports(&mut app, "acme-lead", "done", Some(3));
    app.sleep_tick(later());
    assert!(runs(&app, "acme-lead"), "stopped under its subagents at the reminder");
    // One reports back, which is a turn; it ends with two left.
    reports(&mut app, "acme-lead", "working", Some(3));
    reports(&mut app, "acme-lead", "done", Some(2));
    app.sleep_tick(later());
    assert!(runs(&app, "acme-lead"));
    // The last ones end: the turn that follows ends with none, and the session stops.
    reports(&mut app, "acme-lead", "working", Some(2));
    reports(&mut app, "acme-lead", "done", None);
    app.sleep_tick(later());
    assert!(asleep(&app, "acme-lead"));
}

/// Outside the limit the tasks in its CLI keep a session awake too, for an hour from the last
/// hook that said so: no hook comes from a task that hangs, and the session isn't kept for good.
#[test]
fn tasks_in_the_cli_keep_a_session_awake_for_an_hour_with_no_hook() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    (app.config.sleep_after, app.config.max_awake) = (Some(900), None);
    up(&mut app, "ENG-53", AgentState::Working);
    reports(&mut app, "ENG-53", "done", Some(1));
    app.sleep_tick(in_mins(59));
    assert!(runs(&app, "ENG-53"), "put to sleep under its task");
    // A hook that still says so starts the hour again: the task is alive.
    let i = index(&app, "ENG-53");
    app.tickets[i].watch.background = Instant::now().checked_sub(Duration::from_secs(7200));
    reports(&mut app, "ENG-53", "done", Some(1));
    app.sleep_tick(in_mins(59));
    assert!(runs(&app, "ENG-53"), "the hour wasn't counted from the last hook");
    app.sleep_tick(in_mins(61));
    assert!(asleep(&app, "ENG-53"));
}

/// Work under way keeps a session up at the limit for an hour from when its CLI got there, and
/// no longer: after it the session stops when its turn ends, whatever its CLI lists and whatever
/// runs under it (a dev server, a watcher, an agent's follower of events, none of which ends by
/// itself). One clock for the CLI, which no turn and no later look at the limits restarts. What
/// the user asked for stays, as does a turn that runs.
#[test]
fn work_under_way_keeps_a_session_up_for_an_hour_from_the_limit() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    (app.config.sleep_after, app.config.max_awake) = (None, None);
    for key in ["acme-lead", "ENG-53", "ENG-70", "ENG-52"] {
        up(&mut app, key, AgentState::Done);
    }
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    let reached = app.limited_since(Cli::Claude).unwrap();
    // The agent's CLI lists a task (its follower of events, say) at each turn's end; a look
    // finds a dev server under ENG-53 and under ENG-70 whenever it's taken; the user typed into
    // ENG-52, which has one too.
    app.on_key(key(KeyCode::Up));
    let work = |app: &mut App, at: Instant| {
        reports(app, "acme-lead", "done", Some(1));
        for key in ["ENG-53", "ENG-70", "ENG-52"] {
            let i = index(app, key);
            app.tickets[i].watch.busy = at.checked_sub(Duration::from_secs(1));
        }
        let lead = index(app, "acme-lead");
        app.tickets[lead].watch.background = at.checked_sub(Duration::from_secs(1));
    };
    let all = ["acme-lead", "ENG-53", "ENG-70", "ENG-52"];
    work(&mut app, in_mins(1));
    app.sleep_tick(in_mins(1));
    assert!(all.iter().all(|key| runs(&app, key)), "stopped under its work");
    // Half an hour on the agent runs a turn, and the limits are looked at again with a new
    // reading: neither moves the clock.
    reports(&mut app, "acme-lead", "working", Some(1));
    week(&mut app, Cli::Claude, 85.0);
    assert_eq!(app.limited_since(Cli::Claude), Some(reached));
    work(&mut app, in_mins(59));
    app.sleep_tick(in_mins(59));
    assert!(all.iter().all(|key| runs(&app, key)), "stopped within the hour");
    // The hour is up: they stop with their work still there, but for one in a turn, which
    // finishes it, and the one the user asked for.
    work(&mut app, in_mins(61));
    let turn = index(&app, "ENG-70");
    app.tickets[turn].status.state = AgentState::Working;
    app.sleep_tick(in_mins(61));
    assert!(asleep(&app, "acme-lead") && asleep(&app, "ENG-53"));
    assert!(runs(&app, "ENG-70") && runs(&app, "ENG-52"));
    app.tickets[turn].status.state = AgentState::Done;
    app.sleep_tick(in_mins(61));
    assert!(asleep(&app, "ENG-70") && runs(&app, "ENG-52"));
    // Under the limit and at it again: a new hour.
    limit(&mut app, Cli::Claude, None);
    limit(&mut app, Cli::Claude, Some(80));
    assert!(app.limited_since(Cli::Claude).unwrap() > reached);
}

/// Work found under a session counts for a minute, until the next look: one found long ago says
/// nothing of now, and the session is looked at again (and, with nothing under it, stopped).
#[test]
fn work_found_under_a_session_counts_until_the_next_look() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    (app.config.sleep_after, app.config.max_awake) = (None, None);
    up(&mut app, "ENG-53", AgentState::Done);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    let (i, now) = (index(&app, "ENG-53"), later());
    app.tickets[i].watch.busy = now.checked_sub(Duration::from_secs(59));
    app.sleep_tick(now);
    assert!(runs(&app, "ENG-53"));
    app.tickets[i].watch.busy = now.checked_sub(Duration::from_secs(60));
    app.sleep_tick(now);
    assert!(asleep(&app, "ENG-53"));
}

/// A session's own processes are noted as it settles, whatever the settings: with sleeping set to
/// never, no cap and no limit reached, too. Noted only once a limit is reached, they'd take in
/// a dev server it started before that, which would then go down with the CLI.
#[test]
fn work_started_before_the_limit_is_reached_keeps_its_session_up() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    (app.config.sleep_after, app.config.max_awake) = (None, None);
    up(&mut app, "ENG-53", AgentState::Done);
    let i = index(&app, "ENG-53");
    let id = (app.tickets[i].t.repo.clone(), "ENG-53".to_string());
    assert!(app.tickets[i].watch.baseline.is_none());
    app.sleep_tick(later());
    assert!(app.tickets[i].watch.baseline.is_some(), "not noted until something can sleep");
    assert!(runs(&app, "ENG-53"));
    // As a look at a real CLI finds it then: its own two helpers. A dev server starts after.
    app.tickets[i].watch.baseline = Some([10, 11].into());
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    app.scanned(&id, "launch-1", Scan::Check, Ok([10, 11, 12].into()));
    assert!(runs(&app, "ENG-53") && app.tickets[i].watch.busy.is_some());
    // A look that fails says nothing either way, and the next one waits (`Watch::may_look`).
    app.tickets[i].watch.scanning = true;
    app.scanned(&id, "launch-1", Scan::Check, Err("ps: not found".into()));
    let watch = &app.tickets[i].watch;
    assert!(runs(&app, "ENG-53") && !watch.scanning && watch.failed.is_some());
    // Once that has ended, the next look, a minute on as the tick takes it, stops the session.
    app.tickets[i].watch.busy = Instant::now().checked_sub(Duration::from_secs(60));
    app.scanned(&id, "launch-1", Scan::Check, Ok([10, 11].into()));
    assert!(asleep(&app, "ENG-53"));
}

/// A session the limit would stop that work under it keeps up is still running, for up to an
/// hour: the cap on sessions awake counts it, and so takes one more of the rest.
#[test]
fn the_cap_counts_a_held_session_that_work_keeps_up() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    (app.config.sleep_after, app.config.max_awake) = (None, Some(2));
    let now = later();
    // ENG-53 runs in Claude; ENG-61 and ENG-70 in Codex, ENG-61 the longer unselected.
    let other = index(&app, "ENG-70");
    app.tickets[other].t.cli = Cli::Codex;
    for (key, idle) in [("ENG-53", 5), ("ENG-61", 50), ("ENG-70", 20)] {
        up(&mut app, key, AgentState::Done);
        let i = index(&app, key);
        app.tickets[i].watch.selected = now.checked_sub(Duration::from_secs(idle * 60)).unwrap();
    }
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    // A look found work under ENG-53 a second ago.
    let held = index(&app, "ENG-53");
    app.tickets[held].watch.busy = now.checked_sub(Duration::from_secs(1));
    app.sleep_tick(now);
    assert!(runs(&app, "ENG-53"), "stopped under its work");
    assert!(asleep(&app, "ENG-61") && runs(&app, "ENG-70"), "three run, past a cap of two");
}

/// At the limit nothing starts unasked: not the selected session, nor one marked to start
/// unselected (a new agent, a fork). `prefix R` is the user's ask, and the other CLI's sessions
/// start as ever.
#[test]
fn at_the_limit_no_session_starts_until_the_user_asks() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    // Each held by `taskman resume` here, so a start that's tried shows as running elsewhere.
    let holds = [held_outside("ENG-52"), held_outside("ENG-53"), held_outside("ENG-61")];
    // The selected one, not started since taskman did.
    let i = index(&app, "ENG-52");
    app.tickets[i].status.state = AgentState::NotStarted;
    app.ensure_selected_session();
    assert_eq!(app.tickets[i].away, None, "it started unasked");
    let pane = pane_text(&draw(&mut app, 80, 24));
    assert!(pane.contains("Claude limit reached"), "{pane}");
    // One marked to start without being selected: not started, and not tried again each tick.
    let j = index(&app, "ENG-53");
    (app.tickets[j].status.state, app.tickets[j].start) = (AgentState::NotStarted, true);
    app.ensure_selected_session();
    assert!(!app.tickets[j].start && app.tickets[j].away.is_none());
    // `prefix R` on the selected one is the user asking for it.
    prefix(&mut app, KeyCode::Char('R'));
    assert_eq!(toast(&app), Some("Restarting Claude session…"));
    app.ensure_selected_session();
    assert_eq!(app.tickets[i].away, Some(Away::Outside), "no start was tried");
    assert_eq!(app.tickets[j].away, None, "the ask was for the one");
    // ENG-61 runs in Codex, which is under its own limit.
    let k = index(&app, "ENG-61");
    app.tickets[k].status.state = AgentState::NotStarted;
    app.select(k);
    app.ensure_selected_session();
    assert_eq!(app.tickets[k].away, Some(Away::Outside), "no start was tried");
    // Enter on a session that runs in another terminal does nothing, so it asks for nothing:
    // when that terminal lets go of it, it doesn't start here unasked.
    app.select(i);
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Char('x')));
    app.on_paste("a prompt");
    assert!(app.tickets[i].asked, "set by `prefix R` above");
    app.tickets[i].asked = false;
    app.on_key(key(KeyCode::Enter));
    assert!(!app.tickets[i].asked && app.tickets[i].away == Some(Away::Outside));
    drop(holds);
}

/// The user's other ways to start a session are their ask for it too, or it would stay held
/// with its pane still saying that Enter starts it: Enter to try a failed worktree again, and
/// `prefix M` to run in the main checkout instead.
#[test]
fn starting_a_ticket_whose_worktree_failed_is_the_users_ask_at_the_limit() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    let (i, _) = failed_worktree(&mut app);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    assert!(!app.tickets[i].asked);
    app.on_key(key(KeyCode::Enter));
    assert!(app.tickets[i].asked, "Enter, to try its worktree again");
    app.tickets[i].asked = false;
    // It fails again: the folder is still in the way.
    app.resume_worktrees();
    settle(&mut app);
    prefix(&mut app, KeyCode::Char('M'));
    assert_eq!(app.tickets[i].t.cwd, app.tickets[i].t.repo, "{:?}", toast(&app));
    assert!(app.tickets[i].asked, "`prefix M`");
}

/// Likewise Enter where a ticket's worktree is gone (it's made again), on a session whose copy
/// runs in the background (the copy is stopped), and on one that's back from another terminal.
#[test]
fn enter_on_a_session_that_cant_start_yet_is_the_users_ask_at_the_limit() {
    let at_the_limit = |app: &mut App| {
        limit(app, Cli::Claude, Some(80));
        week(app, Cli::Claude, 83.0);
    };
    // Its worktree was found gone before the limit was reached.
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    let (i, _, _) = gone_worktree(&mut app, false);
    app.ensure_selected_session();
    assert_eq!(app.tickets[i].gone, Some(Gone::Worktree));
    at_the_limit(&mut app);
    app.on_key(key(KeyCode::Enter));
    assert!(app.tickets[i].creating && app.tickets[i].asked);
    settle_until(&mut app, |app| !app.tickets[i].creating);

    // A copy of it runs in the background.
    let (mut app, _) = at_eng_52();
    app.stop_background = std::sync::Arc::new(|_| Ok(()));
    attach_ended(&mut app, "ENG-52", BACKGROUND, 1);
    at_the_limit(&mut app);
    app.on_key(key(KeyCode::Enter));
    let tv = &app.tickets[app.sel];
    assert!(tv.background.as_ref().is_some_and(|b| b.stopping) && tv.asked);
    settle(&mut app);

    // Back from another terminal. (Resumed there again first, so no CLI starts in the test.)
    let (mut app, _) = at_eng_52();
    let i = app.sel;
    let outside = held_outside("ENG-52");
    app.poll_status();
    if let Some(reaper) = app.tickets[i].take_reaper() {
        reaper.wait();
    }
    drop(outside);
    app.poll_status();
    assert_eq!(app.tickets[i].away, Some(Away::Back));
    at_the_limit(&mut app);
    let again = held_outside("ENG-52");
    app.on_key(key(KeyCode::Enter));
    assert!(app.tickets[i].asked && app.tickets[i].away == Some(Away::Outside));
    drop(again);
}

/// What the user does in taskman starts a session at the limit, as Enter in one does: the Add
/// form's new ticket and new agent, a fork, and a request of an agent's that they approve in its
/// dialog. Each is theirs alone, so nothing else starts with it.
#[test]
fn what_the_user_adds_at_the_limit_starts() {
    let at_the_limit = || {
        let mut app = acme_app();
        lay_out(&mut app, 80, 24);
        app.github.insert("/src/acme".into(), crate::github::Gh::NotGit);
        limit(&mut app, Cli::Claude, Some(80));
        week(&mut app, Cli::Claude, 83.0);
        app
    };
    // Tried, a start finds the session held by `taskman resume` here: running elsewhere.
    let started = |app: &mut App, key: &str| {
        let hold = held_outside(key);
        for _ in 0..3 {
            app.ensure_selected_session();
        }
        drop(hold);
        let tv = &app.tickets[index(app, key)];
        (tv.asked, tv.away == Some(Away::Outside))
    };

    // A new ticket from the form.
    let mut app = at_the_limit();
    let listed = crate::app::add_form::OpenIssues::Listed(Vec::new());
    app.open_issues.insert("/src/acme".into(), (Instant::now(), listed));
    open_ticket_form_on_ticket(&mut app, 0);
    type_text(&mut app, "ENG-90");
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::Normal), "{:?}", toast(&app));
    assert_eq!(started(&mut app, "ENG-90"), (true, true));
    // One that's open already is only switched to: no ask for a session the limit stopped.
    open_ticket_form_on_ticket(&mut app, 0);
    type_text(&mut app, "ENG-53");
    app.on_key(key(KeyCode::Enter));
    assert_eq!(toast(&app), Some("ENG-53 is already open; switched to it"));
    assert!(!app.tickets[index(&app, "ENG-53")].asked);

    // A new agent from the form.
    let mut app = at_the_limit();
    app.open_ticket_form(Some(0));
    type_text(&mut app, "tester");
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::Normal), "{:?}", toast(&app));
    assert_eq!(started(&mut app, "acme-tester"), (true, true));

    // A fork of the selected session, which says it starts, and does.
    let mut app = at_the_limit();
    let lead = index(&app, "acme-lead");
    app.tickets[lead].t.session_id = Some("sid-lead".into());
    Cli::Claude.leave_transcript("sid-lead");
    app.select(lead);
    prefix(&mut app, KeyCode::Char('f'));
    type_text(&mut app, "Deep dive");
    app.on_key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(
        toast(&app),
        Some("Forked acme-lead into ✦ deep-dive: it starts with its conversation so far")
    );
    assert_eq!(started(&mut app, "acme-deep-dive"), (true, true));
    assert!(!app.tickets[lead].asked, "the source wasn't asked for");

    // An agent's request for a new agent, approved in its dialog.
    let mut app = at_the_limit();
    let req = serde_json::json!({
        "repo": "/src/acme", "from": "✦ lead", "reply_by": 0,
        "items": [{ "kind": "agent", "name": "tester", "role": "Run the tests" }],
    });
    app.asking.push_back(crate::app::Asking {
        id: "0001".into(),
        req: serde_json::from_value(req).unwrap(),
        closed: false,
        folder: None,
    });
    app.ask_next();
    let Mode::ConfirmAgent(ask) = &mut app.mode else { panic!("no dialog") };
    ask.shown = ago(crate::app::ASK_ARMS.as_secs_f32()).unwrap();
    app.on_key(key(KeyCode::Enter));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(started(&mut app, "acme-tester"), (true, true));

    // Tickets an agent asked to have created, which the user approved: added once the tracker
    // has made them, and the command is told their sessions are starting, as they are.
    let mut app = at_the_limit();
    up(&mut app, "acme-lead", AgentState::Working);
    let req = serde_json::json!({
        "repo": "/src/acme", "from": "✦ lead", "reply_by": util::now() + 60, "worktree": false,
        "items": [{ "kind": "new", "title": "Build log" }],
    });
    let made = crate::tracker::Created {
        key: "ENG-93".into(),
        at: "https://linear.app/acme/issue/ENG-93".into(),
        file: None,
    };
    app.created("0002", &serde_json::from_value(req).unwrap(), vec![Ok(made)]);
    let lines = reply("0002");
    assert_eq!(
        lines.last().unwrap().text,
        "Added ENG-93 \"Build log\" to acme; in the main checkout. Its session is starting: \
         message it as ENG-93 once ListAgents lists it"
    );
    assert_eq!(started(&mut app, "ENG-93"), (true, true));
}

/// What an agent adds by itself (`taskman add` with no dialog: a ticket that exists) is held at
/// the limit like any other session, and the command is told so: added, its session waiting for
/// the user, with the limit named. Not that it's starting, which the agent would wait on.
#[test]
fn what_an_agent_adds_at_the_limit_waits_for_the_user() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "acme-lead", AgentState::Working);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    request(
        "0001",
        &serde_json::json!({
            "repo": "/src/acme", "from": "✦ lead", "worktree": false,
            "reply_by": util::now() + 60,
            "items": [{ "kind": "ticket", "key": "ENG-90", "title": "Export to CSV" }],
        }),
    );
    app.take_inbox();
    let [line] = &reply("0001")[..] else { panic!("one line") };
    assert!(line.ok, "{line:?}");
    assert_eq!(
        line.text,
        "Added ENG-90 \"Export to CSV\" to acme; in the main checkout. Its session waits for the \
         user to start it: Claude is at the usage limit the user set in taskman (80% of the \
         week), where sessions stop and none starts until usage is under it again or the user \
         starts one"
    );
    let i = index(&app, "ENG-90");
    let hold = held_outside("ENG-90");
    for _ in 0..3 {
        app.ensure_selected_session();
    }
    let tv = &app.tickets[i];
    assert!(!tv.asked && tv.away.is_none(), "it started at the limit");
    // Selected, its pane says it waits, and Enter starts it.
    app.select(i);
    let pane = pane_text(&draw(&mut app, 80, 24));
    assert!(pane.contains("ENG-90's session waits until Claude is under your limit"), "{pane}");
    app.on_key(key(KeyCode::Enter));
    app.ensure_selected_session();
    assert_eq!(app.tickets[i].away, Some(Away::Outside), "no start was tried");
    drop(hold);
    // Under the limit the same request is told its session is starting.
    limit(&mut app, Cli::Claude, None);
    request(
        "0002",
        &serde_json::json!({
            "repo": "/src/acme", "from": "✦ lead", "worktree": false,
            "reply_by": util::now() + 60, "items": [{ "kind": "ticket", "key": "ENG-91" }],
        }),
    );
    app.take_inbox();
    let [line] = &reply("0002")[..] else { panic!("one line") };
    assert_eq!(
        line.text,
        "Added ENG-91 to acme; in the main checkout. Its session is starting: message it as \
         ENG-91 once ListAgents lists it"
    );
}

/// A limit reached in the pass that also answers a request is the toast that shows: it's said
/// once, and the request's own would take its place before a frame was drawn. That one is in the
/// log. The request is answered by the limit as it is now.
#[test]
fn a_limit_reached_as_a_request_is_answered_is_the_toast_shown() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "acme-lead", AgentState::Working);
    // The reading that takes Claude over its limit is in, and no look has been taken since.
    Cli::Claude.set_limit(&mut app.config, Some(80));
    read(&mut app, Cli::Claude, 83.0);
    assert!(!app.limited(Cli::Claude));
    request(
        "0001",
        &serde_json::json!({
            "repo": "/src/acme", "from": "✦ lead", "worktree": false,
            "reply_by": util::now() + 60, "items": [{ "kind": "ticket", "key": "ENG-90" }],
        }),
    );
    app.take_inbox();
    assert_eq!(toast(&app).unwrap(), reached("Claude", "80% of the week"));
    let [line] = &reply("0001")[..] else { panic!("one line") };
    assert!(line.text.contains("Its session waits for the user to start it"), "{line:?}");
    let log: Vec<&str> = app.toast_log.iter().map(|l| l.msg.as_str()).collect();
    assert!(log.iter().any(|msg| msg.contains("ENG-90")), "{log:?}");
    // Back under it in a pass that answers another: that's the one shown too.
    Cli::Claude.set_limit(&mut app.config, None);
    request(
        "0002",
        &serde_json::json!({
            "repo": "/src/acme", "from": "✦ lead", "worktree": false,
            "reply_by": util::now() + 60, "items": [{ "kind": "ticket", "key": "ENG-91" }],
        }),
    );
    app.take_inbox();
    assert_eq!(
        toast(&app),
        Some("Claude is under its limit again · stopped sessions start when selected")
    );
}

/// Leaves a `taskman wake` request for `key`, whose command waits 20 seconds more.
fn wake(id: &str, key: &str) {
    request(
        id,
        &serde_json::json!({
            "repo": "/src/acme", "from": "✦ lead", "reply_by": util::now() + 20,
            "items": [{ "kind": "wake", "key": key }],
        }),
    );
}

/// `taskman wake` is refused at the limit, with the reason for the agent that asked; under it, the
/// same wake starts the session. A wake whose start the limit overtakes is told so too, rather
/// than that the session is starting.
#[test]
fn a_wake_is_refused_at_the_limit() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    let i = index(&app, "ENG-53");
    let tv = &mut app.tickets[i];
    (tv.session, tv.asleep, tv.status.state) = (None, true, AgentState::Done);
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    wake("0001", "ENG-53");
    app.take_inbox();
    let [line] = &reply("0001")[..] else { panic!("one line") };
    assert!(!line.ok, "{line:?}");
    assert_eq!(
        line.text,
        "ENG-53 wasn't woken: Claude is at the usage limit the user set in taskman (80% of the \
         week), where sessions stop and none starts until usage is under it again or the user \
         starts one"
    );
    assert!(!app.tickets[i].start && app.tickets[i].asleep);
    // Under the limit the wake is taken.
    limit(&mut app, Cli::Claude, None);
    wake("0002", "ENG-53");
    app.take_inbox();
    let answer = store::state_dir().join("inbox").join("0002.reply.json");
    assert!(app.tickets[i].start && !answer.exists());
    // The limit is reached before the start is tried: it isn't, and the wake is answered.
    limit(&mut app, Cli::Claude, Some(80));
    app.ensure_selected_session();
    let tv = &app.tickets[i];
    assert!(!tv.start && tv.asleep && tv.away.is_none(), "it started at the limit");
    app.take_inbox();
    let [line] = &reply("0002")[..] else { panic!("one line") };
    let refused = "ENG-53 wasn't woken: Claude is at the usage limit the user set in taskman";
    assert!(!line.ok && line.text.starts_with(refused), "{line:?}");
    assert!(app.waking.is_empty());
    // The user takes the limit away in Settings, and a wake is next: it goes by the limits as
    // they are when it's taken, not as they were at the last look.
    Cli::Claude.set_limit(&mut app.config, None);
    wake("0003", "ENG-53");
    app.take_inbox();
    assert!(!app.limited(Cli::Claude) && app.tickets[i].start, "{:?}", toast(&app));
}

/// A session that still runs at the limit is on its way out once its turn has ended: a wake that
/// called it awake would have the agent message one that's gone by then. It's told the session
/// is stopping, and why. One that stays up meanwhile (a turn under way, work of its own still
/// running in the hour from the limit, or the user's ask) is awake as ever.
#[test]
fn a_wake_for_a_session_the_limit_is_stopping_says_so() {
    // ENG-53 running, its CLI's last hook saying `state`.
    let at_the_limit = |state: &str| {
        let mut app = acme_app();
        lay_out(&mut app, 80, 24);
        up(&mut app, "ENG-53", AgentState::Idle);
        reports(&mut app, "ENG-53", state, None);
        limit(&mut app, Cli::Claude, Some(80));
        week(&mut app, Cli::Claude, 83.0);
        app
    };
    let answer = |app: &mut App| {
        wake("0001", "ENG-53");
        app.take_inbox();
        let [line] = &reply("0001")[..] else { panic!("one line") };
        (line.ok, line.text.clone())
    };
    let stopping = (
        false,
        "ENG-53 is stopping: Claude is at the usage limit the user set in taskman (80% of the \
         week), where sessions stop and none starts until usage is under it again or the user \
         starts one"
            .to_string(),
    );
    // Its turn over: stopping, before it has settled too.
    let mut app = at_the_limit("done");
    let i = index(&app, "ENG-53");
    assert!(app.tickets[i].watch.baseline.is_none());
    assert_eq!(answer(&mut app), stopping);
    let awake = (true, "ENG-53 is awake; message it as ENG-53".to_string());
    // A turn under way finishes first.
    let mut app = at_the_limit("working");
    assert_eq!(answer(&mut app), awake);
    // Tasks of its own still run in its CLI, or a look just found work under it: it stays up
    // until that ends, which isn't "stopping".
    let mut app = at_the_limit("working");
    reports(&mut app, "ENG-53", "done", Some(1));
    assert_eq!(answer(&mut app), awake);
    let mut app = at_the_limit("done");
    app.tickets[i].watch.busy = Some(Instant::now());
    assert_eq!(answer(&mut app), awake);
    // An hour after the limit was reached neither keeps it up any more.
    let hour_ago = Instant::now().checked_sub(Duration::from_secs(3600)).unwrap();
    let mut app = at_the_limit("working");
    reports(&mut app, "ENG-53", "done", Some(1));
    app.tickets[i].watch.busy = Some(Instant::now());
    app.limited = vec![(Cli::Claude, hour_ago)];
    assert_eq!(answer(&mut app), stopping);
    // The user asked for it.
    let mut app = at_the_limit("done");
    app.tickets[i].asked = true;
    app.limited = vec![(Cli::Claude, hour_ago)];
    assert_eq!(answer(&mut app), awake);
    // Under the limit, as ever.
    let mut app = at_the_limit("done");
    limit(&mut app, Cli::Claude, None);
    assert_eq!(answer(&mut app), awake);
}

/// A wake's start waits for the session's last CLI to go. The limit reached meanwhile refuses
/// that start at once, so the wake is told now, and not that the session is starting.
#[test]
fn a_wake_the_limit_overtakes_is_refused_while_the_last_cli_still_stops() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    let (_sent, _release) = attach_slow(&mut app, "ENG-53");
    let i = index(&app, "ENG-53");
    let tv = &mut app.tickets[i];
    (tv.status.state, tv.launch) = (AgentState::Done, Some("launch-1".into()));
    tv.sleep();
    assert!(tv.reaping() && tv.asleep);
    wake("0001", "ENG-53");
    app.take_inbox();
    // Under the limit the start waits for the CLI to go.
    app.ensure_selected_session();
    assert!(app.tickets[i].start, "the request was lost");
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    app.ensure_selected_session();
    let tv = &app.tickets[i];
    assert!(tv.reaping() && !tv.start && tv.asleep, "the start still waits");
    app.take_inbox();
    let [line] = &reply("0001")[..] else { panic!("one line") };
    assert!(!line.ok && line.text.contains("Claude is at the usage limit"), "{line:?}");
}

/// Once the agent runs, its tickets not started yet start, one a tick. One held at the limit is
/// passed over, not found again each tick, which would hold up one the user asked for.
#[test]
fn a_held_ticket_does_not_hold_up_the_agents_other_starts() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "acme-lead", AgentState::Working);
    app.select(index(&app, "acme-lead"));
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    let (held, asked) = (index(&app, "ENG-52"), index(&app, "ENG-53"));
    for i in [held, asked] {
        app.tickets[i].status.state = AgentState::NotStarted;
    }
    app.tickets[asked].asked = true;
    // Each held by `taskman resume` here, so a start that's tried shows as running elsewhere.
    let holds = [held_outside("ENG-52"), held_outside("ENG-53")];
    app.ensure_selected_session();
    assert_eq!(app.tickets[asked].away, Some(Away::Outside), "no start was tried");
    assert_eq!(app.tickets[held].away, None, "it started at the limit");
    drop(holds);
}

/// Each CLI's limit stops its own sessions only, and the footer marks each CLI's number on its
/// own.
#[test]
fn each_clis_limit_stops_only_its_own_sessions() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "acme-lead", AgentState::Done);
    up(&mut app, "ENG-52", AgentState::Done);
    up(&mut app, "ENG-53", AgentState::Idle);
    up(&mut app, "ENG-61", AgentState::Idle);
    // Codex at its limit; Claude has none set, at any percent.
    week(&mut app, Cli::Claude, 97.0);
    limit(&mut app, Cli::Codex, Some(80));
    week(&mut app, Cli::Codex, 90.0);
    assert_eq!(toast(&app).unwrap(), reached("Codex", "80% of the week"));
    assert!(app.limited(Cli::Codex) && !app.limited(Cli::Claude));
    // Typing into a Claude session now asks for nothing: it's Codex that's at its limit.
    app.on_key(key(KeyCode::Up));
    assert!(!app.tickets[index(&app, "ENG-52")].asked);
    app.sleep_tick(later());
    assert!(asleep(&app, "ENG-61"));
    assert!(runs(&app, "acme-lead") && runs(&app, "ENG-52") && runs(&app, "ENG-53"));
    assert_eq!(
        usage(&app).unwrap(),
        "Claude: 97% (resets in 2d 12h) · Codex: 90% (limit 80%, resets in 2d 12h)"
    );
    // Claude at its own, later: its sessions stop then, each number marked by its own limit.
    limit(&mut app, Cli::Claude, Some(95));
    assert_eq!(toast(&app).unwrap(), reached("Claude", "95% of the week"));
    app.sleep_tick(later());
    assert!(asleep(&app, "acme-lead") && asleep(&app, "ENG-52") && asleep(&app, "ENG-53"));
    assert_eq!(
        usage(&app).unwrap(),
        "Claude: 97% (limit 95%, resets in 2d 12h) · Codex: 90% (limit 80%, resets in 2d 12h)"
    );
    // Codex under its limit again: Claude's sessions stay stopped, and it's Codex that's named.
    // What the user asked for of Claude meanwhile stays asked for.
    let asked = index(&app, "ENG-53");
    app.tickets[asked].asked = true;
    limit(&mut app, Cli::Codex, None);
    assert_eq!(
        toast(&app),
        Some("Codex is under its limit again · stopped sessions start when selected")
    );
    assert!(app.limited(Cli::Claude) && !app.limited(Cli::Codex));
    assert!(app.tickets[asked].asked, "Codex's lift took a Claude session's ask");
    limit(&mut app, Cli::Claude, None);
    assert!(!app.tickets[asked].asked);
}

/// Both CLIs at their limits in one look are said in one toast, as a second would take the
/// first's place; likewise both back under.
#[test]
fn limits_reached_together_are_said_together() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    week(&mut app, Cli::Claude, 83.0);
    week(&mut app, Cli::Codex, 75.0);
    Cli::Claude.set_limit(&mut app.config, Some(80));
    Cli::Codex.set_limit(&mut app.config, Some(70));
    app.limit_tick(util::now());
    assert_eq!(
        toast(&app),
        Some(
            "Claude and Codex limits reached (80% of the week, 70% of the week): sessions stop \
             after their turn · Enter in one to carry on"
        )
    );
    assert!(app.limited(Cli::Claude) && app.limited(Cli::Codex));
    Cli::Claude.set_limit(&mut app.config, None);
    Cli::Codex.set_limit(&mut app.config, None);
    app.limit_tick(util::now());
    assert_eq!(
        toast(&app),
        Some(
            "Claude and Codex are under their limits again · stopped sessions start when \
             selected"
        )
    );
}

/// A reading with no reset time can't say when its week ends, so it counts toward the limit for
/// an hour and no longer: a session stopped on it isn't held for the week the footer keeps
/// showing it. The toast then says what's known, which isn't that usage is under the limit.
#[test]
fn a_reading_with_no_reset_time_holds_for_an_hour() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    Cli::Claude.set_limit(&mut app.config, Some(80));
    bare_week(&mut app, Cli::Claude, 90.0, 60);
    assert!(app.limited(Cli::Claude));
    let now = util::now();
    app.limit_tick(now + 3000);
    assert!(app.limited(Cli::Claude), "let go within the hour");
    app.limit_tick(now + 3600);
    assert!(!app.limited(Cli::Claude));
    assert_eq!(
        toast(&app),
        Some(
            "Claude's last reading is an hour old with no reset time: its limit holds nothing \
             until the next one · stopped sessions start when selected"
        )
    );
    // The next reading counts afresh.
    bare_week(&mut app, Cli::Claude, 91.0, 0);
    assert!(app.limited(Cli::Claude));
    assert_eq!(usage(&app).unwrap(), "Claude: 91% (limit 80%)");

    // The footer marks a number by the limit only while the limit goes by it: not a reading
    // past its hour, which holds no session.
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    Cli::Claude.set_limit(&mut app.config, Some(80));
    bare_week(&mut app, Cli::Claude, 90.0, 3600);
    assert!(!app.limited(Cli::Claude));
    assert_eq!(usage(&app).unwrap(), "Claude: 90% (1h ago)");
}

/// In dollars the limit is the cap: reached at the whole of it by the footer's estimate, and only
/// where the login counts in dollars.
#[test]
fn a_cap_in_dollars_stops_sessions_at_the_whole_of_it() {
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    cap(&mut app, 500.0);
    up(&mut app, "ENG-53", AgentState::Done);
    costs(&app, "ENG-52", "41-1", 0.0);
    costs(&app, "ENG-52", "41-1", 499.0);
    app.poll_status();
    app.limit_tick(util::now());
    assert!(!app.limited(Cli::Claude));
    assert!(usage(&app).unwrap().starts_with("Claude: ~99% (resets in "), "{:?}", usage(&app));
    costs(&app, "ENG-52", "41-1", 520.0);
    app.poll_status();
    app.limit_tick(util::now());
    assert!(app.limited(Cli::Claude) && !app.limited(Cli::Codex));
    assert_eq!(toast(&app).unwrap(), reached("Claude", "$500 a month"));
    let said = usage(&app).unwrap();
    assert!(said.starts_with("Claude: ~104% (limit, resets in "), "{said}");
    app.sleep_tick(later());
    assert!(asleep(&app, "ENG-53"));
    // The cap raised, it's under the limit again.
    app.config.set_claude_cap(Some(1_000_000_000));
    app.limit_tick(util::now());
    assert!(!app.limited(Cli::Claude));

    // A login that reports limits counts in percent: a cap set there stops nothing, whatever was
    // spent, and a percent that isn't set stops nothing either.
    let mut app = acme_app();
    cap(&mut app, 500.0);
    costs(&app, "ENG-70", "41-2", 0.0);
    costs(&app, "ENG-70", "41-2", 900.0);
    app.poll_status();
    week(&mut app, Cli::Claude, 97.0);
    assert!(!app.limited(Cli::Claude));
    assert_eq!(usage(&app).unwrap(), "Claude: 97% (resets in 2d 12h)");
}

/// With no live reading of a CLI's week nothing stops, whatever its limit: before its first
/// response, on a login that reports no limits, and from a week's reset to the next response.
#[test]
fn with_no_live_reading_nothing_is_at_its_limit() {
    let mut app = acme_app();
    let now = util::now();
    for cli in Cli::ALL {
        cli.set_limit(&mut app.config, Some(50));
        assert!(!app.at_limit(cli, now), "{cli:?}");
    }
    // A week that has reset since its last reading.
    let week_over =
        crate::limits::Window { minutes: 10080, resets_at: Some(now - 3600), used: 90.0 };
    let reading = crate::limits::Reading {
        at: now - 7200,
        cli: Cli::Codex.label().into(),
        windows: vec![week_over],
        ..Default::default()
    };
    app.limits.fold(&reading, now);
    app.limit_tick(now);
    assert!(!app.limited(Cli::Codex));
    assert_eq!(toast(&app), None);
    // By the percent the footer shows: 49.96% shows as 49.9%, under a limit of 50.
    week(&mut app, Cli::Claude, 49.96);
    assert!(!app.limited(Cli::Claude));
    week(&mut app, Cli::Claude, 50.0);
    assert!(app.limited(Cli::Claude));
    // With no limit set, never.
    limit(&mut app, Cli::Claude, None);
    week(&mut app, Cli::Claude, 100.0);
    assert!(!app.limited(Cli::Claude));
}
