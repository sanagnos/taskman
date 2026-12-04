use super::*;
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
    let now = util::now();
    let week = crate::limits::Window { minutes: 10080, resets_at: Some(now + 217_800), used };
    let reading = crate::limits::Reading {
        at: now - 60,
        cli: cli.label().into(),
        windows: vec![week],
        ..Default::default()
    };
    app.limits.fold(&reading, now);
    app.limit_tick(now);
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
    let pane = pane_text(&draw(&mut app, 80, 24));
    assert!(pane.contains("Claude limit reached: 80% of the week"), "{pane}");
    let why = "ENG-52's session is stopped until Claude is under your limit again.";
    assert!(pane.contains(why), "{pane}");
    assert!(pane.contains("Press Enter to start it anyway."), "{pane}");
    // Another key isn't the ask.
    app.on_key(key(KeyCode::Char('x')));
    app.ensure_selected_session();
    assert!(app.tickets[app.sel].asleep && app.tickets[app.sel].away.is_none());
    app.on_paste("a prompt");
    app.ensure_selected_session();
    assert!(app.tickets[app.sel].asleep && app.tickets[app.sel].away.is_none());
    // Enter is.
    app.on_key(key(KeyCode::Enter));
    app.ensure_selected_session();
    let tv = &app.tickets[app.sel];
    assert!(!tv.asleep && tv.away == Some(Away::Outside), "no start was tried");
    drop(outside);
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
    // Before the limit: a key to it asks for nothing.
    app.on_key(key(KeyCode::Char('a')));
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    // At it.
    app.on_key(key(KeyCode::Char('b')));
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
    // And a key before the limit alone leaves it to stop.
    let mut app = acme_app();
    lay_out(&mut app, 80, 24);
    up(&mut app, "ENG-52", AgentState::Done);
    app.on_key(key(KeyCode::Char('a')));
    limit(&mut app, Cli::Claude, Some(80));
    week(&mut app, Cli::Claude, 83.0);
    app.sleep_tick(later());
    assert!(asleep(&app, "ENG-52"));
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
    drop(holds);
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
    limit(&mut app, Cli::Codex, None);
    assert_eq!(
        toast(&app),
        Some("Codex is under its limit again · stopped sessions start when selected")
    );
    assert!(app.limited(Cli::Claude) && !app.limited(Cli::Codex));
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
