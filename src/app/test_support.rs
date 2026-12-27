//! What the App's tests and the screens' snapshots (`ui::screens`) share: an App built from saved
//! state alone, with nothing read or started (no tokens, no PR panels, no session, no terminal),
//! a mock project to fill it with, fake sessions, and drawing it into a `TestBackend`.
//!
//! None of it reaches outside the test: unit tests keep their state folder and config file in a
//! scratch folder of their own (`store::scratch`), sessions are `Session::fake`, copying goes out
//! as OSC 52 (`clipboard_out`) rather than through the desktop's clipboard commands, no URL
//! opens in a browser (`browser` records them) and no notification reaches the desktop
//! (`notifications` records them).

use super::{AgentState, App};
use crate::github::{self, Check, CheckState, Pr, PrComment, Review, Thread, Threads};
use crate::session::{
    Session,
    fake::{Release, Sent},
};
use crate::store::{self, Cli, Saved, Ticket};
use crate::tracker::{Comment, Issue};
use crate::ui;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub(crate) fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

pub(crate) fn offline(saved: Saved) -> App {
    let mut app = App::from_saved(
        Path::new("/opt/taskman"),
        saved,
        store::Config::default(),
        crate::update::Updater::disabled(),
        Default::default(),
    );
    app.clipboard = Arc::new(|_| crate::selection::Copied::Osc52);
    app.stop_background = Arc::new(|_| Err("no claude in tests".into()));
    app.open_url = Arc::new(|_| false);
    app.detach_key = Arc::new(|_| {});
    app.notifier = Arc::new(|_, _| false);
    // As a CLI would answer that can fork, with no version known.
    // As though the machine had no sandbox: a test of a sandboxed start sets its own answer.
    #[cfg(target_os = "linux")]
    {
        app.preflight = Arc::new(|_| Err("no sandbox in tests".into()));
        app.at_launch = Arc::new(|_, _| Err("no sandbox in tests".into()));
    }
    app.probe_fork =
        Arc::new(|_| Ok(crate::coding_cli::ForkProbe { version: None, snapshot_off: true }));
    app.welcome.find = Arc::new(|| Some(Cli::Claude));
    // As if the keychain check had found none; a test of the wait before it sets this back.
    app.keychain_probed = true;
    // As if the bug report's lookup had answered, so no test runs the CLIs.
    app.machine = Some(crate::app::help::Machine {
        cli: "Claude Code 2.1.3".into(),
        os: "Ubuntu 24.04.1 LTS".into(),
        terminal: Some("Windows Terminal".into()),
        inside: None,
        ssh: false,
    });
    app
}

pub(crate) fn ticket() -> Ticket {
    serde_json::from_value(
        serde_json::json!({ "key": "ENG-52", "repo": "/src/acme", "cwd": "/src/acme" }),
    )
    .unwrap()
}

/// `secs` ago, for the times a test pretends have passed.
pub(crate) fn ago(secs: f32) -> Option<Instant> {
    Instant::now().checked_sub(Duration::from_secs_f32(secs))
}

/// `secs` ago as the trackers and GitHub write times. Ages show in buckets ("3h"), so a time in
/// the middle of one draws the same however long the test takes.
pub(crate) fn iso(secs: i64) -> String {
    let t = crate::util::now() - secs;
    let (days, s) = (t.div_euclid(86400), t.rem_euclid(86400));
    // Days since 1970 to a civil date (the inverse of `util::days_from_civil`).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s % 3600 / 60, s % 60)
}

pub(crate) fn agent(name: &str, cli: Cli, role: Option<&str>) -> Ticket {
    serde_json::from_value(serde_json::json!({
        "key": format!("acme-{name}"), "repo": "/src/acme", "cwd": "/src/acme", "agent": name, "cli": cli, "role": role,
    }))
    .unwrap()
}

pub(crate) const MIN: i64 = 60;
pub(crate) const HOUR: i64 = 3600;

/// A mock world: project acme on Linear with two agents and four tickets (ENG-53 stacked on
/// ENG-52, ENG-61 on Codex), and project notes, folded, with no tracker. ENG-52 is selected.
pub(crate) fn acme() -> Saved {
    let t = |key: &str, extra: serde_json::Value| {
        let mut v = serde_json::json!({
            "key": key, "repo": "/src/acme", "cwd": format!("/src/acme-{key}"),
            "branch": format!("{}-work", key.to_lowercase()), "created_worktree": true,
            "seen_jira": [], "seen_gh": [],
        });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    };
    serde_json::from_value(serde_json::json!({
        "projects": [
            { "name": "acme", "repo": "/src/acme", "tracker": { "provider": "linear", "site": "acme", "key": "ENG" } },
            { "name": "notes", "repo": "/src/notes", "collapsed": true },
        ],
        "tickets": [
            { "key": "acme-lead", "repo": "/src/acme", "cwd": "/src/acme", "agent": "lead",
              "role": "Coordinate the tickets" },
            { "key": "acme-release-notes-reviewer", "repo": "/src/acme", "cwd": "/src/acme",
              "agent": "release-notes-reviewer" },
            t("ENG-52", serde_json::json!({ "branch": "eng-52-login", "seen_jira": ["c1"], "seen_gh": ["r:r1"] })),
            t("ENG-53", serde_json::json!({ "base": { "key": "ENG-52", "branch": "eng-52-login" } })),
            t("ENG-61", serde_json::json!({ "cli": "codex" })),
            t("ENG-70", serde_json::json!({})),
            { "key": "notes-writer", "repo": "/src/notes", "cwd": "/src/notes", "agent": "writer" },
        ],
        "selected": 2,
    }))
    .unwrap()
}

/// `acme_app`'s Linear token couldn't be read, for `why`.
pub(crate) fn token_failed(app: &mut App, why: &str) {
    app.trackers.token_read("env:ACME_LINEAR_TOKEN", Err(why.into()), &app.config, &app.projects);
}

/// `acme()` as the TUI holds it a while after starting: each session in a state, the panels
/// fetched, GitHub ready in acme. ENG-52's issue has a comment and its PR a review the user
/// hasn't seen.
pub(crate) fn acme_app() -> App {
    let mut app = offline(acme());
    app.github.insert("/src/acme".into(), github::Gh::Ready);
    let account = serde_json::json!({ "id": "linear-1", "provider": "linear", "site": "acme", "token": "env:ACME_LINEAR_TOKEN" });
    app.config.accounts.push(serde_json::from_value(account).unwrap());
    app.trackers.token_read(
        "env:ACME_LINEAR_TOKEN",
        Ok("lin_mock".into()),
        &app.config,
        &app.projects,
    );
    let states = [
        ("acme-lead", AgentState::Done, false),
        ("acme-release-notes-reviewer", AgentState::Idle, true),
        ("ENG-52", AgentState::Done, true),
        ("ENG-53", AgentState::Needs, false),
        ("ENG-61", AgentState::Working, false),
        ("ENG-70", AgentState::Exited, false),
        ("notes-writer", AgentState::Needs, false),
    ];
    for (key, state, seen) in states {
        let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
        tv.status.state = state;
        tv.status.seen = seen;
    }
    for tv in &mut app.tickets {
        if tv.t.agent.is_some() {
            continue;
        }
        let n: u64 = tv.t.key[4..].parse().unwrap();
        let mut found = issue(&tv.t.key);
        let mut found_pr = pr(n + 76, &tv.t.branch.clone().unwrap_or_default());
        match tv.t.key.as_str() {
            "ENG-53" => {
                found_pr.is_draft = true;
                found_pr.base = "eng-52-login".into();
                found_pr.checks.truncate(1);
                found_pr.checks[0].state = CheckState::Pending;
                found_pr.reviews.clear();
                found_pr.review_decision = crate::github::Decision::Unset;
            }
            "ENG-61" => found.comments.clear(),
            "ENG-70" => {
                tv.pr.finish(Ok(None));
                tv.jira.finish(Ok(found));
                continue;
            }
            _ => {}
        }
        tv.jira.finish(Ok(found));
        tv.pr.finish(Ok(Some(found_pr)));
        tv.jira.fetched_at = ago(150.0);
        tv.pr.fetched_at = ago(30.0);
    }
    app
}

/// `acme_app` with `n` more tickets in acme, ENG-71 on, their issues and PRs fetched: a sidebar
/// longer than the screen. The last one needs you; the others haven't started.
pub(crate) fn long_sidebar(n: usize) -> App {
    let mut app = acme_app();
    let summaries = [
        "Export the audit log",
        "Dark mode for the dashboard",
        "Retry failed webhooks",
        "Archive projects by age",
    ];
    for k in 0..n {
        let key = format!("ENG-{}", 71 + k);
        let t: Ticket = serde_json::from_value(serde_json::json!({
            "key": key, "repo": "/src/acme", "cwd": format!("/src/acme-{key}"),
            "branch": format!("{}-work", key.to_lowercase()), "created_worktree": true,
            "seen_jira": [], "seen_gh": [],
        }))
        .unwrap();
        let mut tv = super::TicketView::new(t);
        let mut found = issue(&key);
        found.summary = summaries[k % summaries.len()].into();
        found.comments.clear();
        tv.jira.finish(Ok(found));
        tv.pr.finish(Ok(Some(pr(147 + k as u64, &format!("{}-work", key.to_lowercase())))));
        tv.status.seen = true;
        if k + 1 == n {
            tv.status.state = AgentState::Needs;
            tv.status.seen = false;
        }
        app.tickets.push(tv);
    }
    app
}

/// `acme_app` with `n` projects in all: acme, notes, then acme-02 and on, with no tracker.
pub(crate) fn many_projects(n: usize) -> App {
    let mut app = acme_app();
    for k in app.projects.len()..n {
        let name = format!("acme-{k:02}");
        let project = serde_json::json!({ "name": name, "repo": format!("/src/{name}") });
        app.projects.push(serde_json::from_value(project).unwrap());
    }
    app
}

pub(crate) fn issue(key: &str) -> Issue {
    let comment = |id: &str, author: &str, secs: i64, body: &str| Comment {
        id: id.into(),
        author: author.into(),
        created: iso(secs),
        body: body.into(),
    };
    let summary = match key {
        "ENG-52" => "Sign in with a magic link",
        "ENG-53" => "Single sign-on for teams",
        "ENG-61" => "Rate-limit the export endpoint",
        _ => "Remove the legacy importer",
    };
    Issue {
        summary: summary.into(),
        status: "In Progress".into(),
        status_category: "indeterminate".into(),
        issue_type: "Feature".into(),
        priority: "High".into(),
        assignee: "Dana Reyes".into(),
        description: "Users get a link by email and are signed in when they open it.\n\nThe link expires after 15 minutes and works once.".into(),
        comments: vec![
            comment("c2", "Sam Okafor", 3 * HOUR + 30 * MIN, "Can the link carry the page the user came from?"),
            comment("c1", "Dana Reyes", 2 * 24 * HOUR + 5 * HOUR, "Design is in the spec."),
        ],
        comments_left_out: 3,
        branch: String::new(),
        prs: Vec::new(),
    }
}

pub(crate) fn pr(number: u64, branch: &str) -> Pr {
    let now = crate::util::now();
    let check = |name: &str, state, secs: i64| Check {
        name: name.into(),
        state,
        when: Some(now - secs),
        url: format!("https://github.com/acme/acme/actions/runs/{number}"),
    };
    let thread = |path: &str, line, resolved, body: &str| Thread {
        path: path.into(),
        line: Some(line),
        resolved,
        outdated: false,
        comments: vec![PrComment {
            id: format!("t{line}"),
            author: "sam-okafor".into(),
            when: iso(HOUR + 30 * MIN),
            body: body.into(),
            url: String::new(),
        }],
        left_out: 0,
    };
    Pr {
        number,
        title: "Sign in with a magic link".into(),
        url: format!("https://github.com/acme/acme/pull/{number}"),
        state: crate::github::PrState::Open,
        is_draft: false,
        review_decision: crate::github::Decision::ChangesRequested,
        mergeable: crate::github::Mergeable::Yes,
        head: branch.into(),
        cross_repository: false,
        head_oid: "0123456789abcdef".into(),
        base: "main".into(),
        checks: vec![
            check("test (ubuntu)", CheckState::Pass, 40 * MIN + 30),
            check("test (macos)", CheckState::Fail, 35 * MIN + 30),
            check("clippy", CheckState::Pass, 45 * MIN + 30),
        ],
        reviews: vec![
            Review {
                id: "r1".into(),
                author: "dana-reyes".into(),
                state: crate::github::ReviewState::Commented,
                when: iso(5 * HOUR + 30 * MIN),
                body: "Looks close.".into(),
                url: String::new(),
            },
            Review {
                id: "r2".into(),
                author: "sam-okafor".into(),
                state: crate::github::ReviewState::ChangesRequested,
                when: iso(2 * HOUR + 30 * MIN),
                body: "The link must expire.".into(),
                url: String::new(),
            },
        ],
        comments: vec![PrComment {
            id: "p1".into(),
            author: "dana-reyes".into(),
            when: iso(50 * MIN + 30),
            body: "Rebased on main.".into(),
            url: String::new(),
        }],
        threads: Ok(Threads {
            list: vec![
                thread("src/auth/link.rs", 42, false, "Use a constant-time compare here."),
                thread("src/auth/mail.rs", 7, true, "Typo in the subject."),
            ],
            total: 2,
        }),
        stamp: Default::default(),
    }
}

/// Project `p` sandboxed as a state from before each session chose loads it (`store::chosen`):
/// the default for new sessions, and each of its tickets and agents sandboxed.
pub(crate) fn sandbox_all(app: &mut App, p: usize) {
    app.projects[p].sandboxed = true;
    let repo = app.projects[p].repo.clone();
    for tv in app.tickets.iter_mut().filter(|tv| tv.t.repo == repo) {
        tv.t.sandboxed = true;
    }
}

/// Lays the App out on a screen `w` by `h`, as `tick` does without its other work.
pub(crate) fn lay_out(app: &mut App, w: u16, h: u16) {
    app.lay_out(Rect::new(0, 0, w, h));
}

/// Gives ticket `key` a session with no process, the size of the Claude pane, which shows
/// `screen`; returns what's sent to it.
pub(crate) fn attach(app: &mut App, key: &str, screen: &str) -> Sent {
    let a = app.areas.claude;
    let (session, sent) = Session::fake(a.height, a.width);
    session.output(screen.replace('\n', "\r\n").as_bytes());
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
    tv.session = Some(session);
    sent
}

/// Gives ticket `key` a session that showed `screen` and was then put to sleep, as the sleep path
/// puts one (`TicketView::sleep`): stopped, its last screen kept.
pub(crate) fn attach_asleep(app: &mut App, key: &str, screen: &str) {
    attach(app, key, screen);
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
    tv.status.state = AgentState::Done;
    tv.sleep();
}

/// Gives ticket `key` a session that printed `screen` and exited with `code`, and lets the poll
/// notice.
pub(crate) fn attach_ended(app: &mut App, key: &str, screen: &str, code: u32) {
    attach(app, key, screen);
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
    tv.session.as_mut().unwrap().exit(code);
    tv.launch = Some("launch-1".into());
    app.poll_status();
}

/// Gives ticket `key` a session that printed `screen` before its reader panicked, and lets the
/// poll notice.
pub(crate) fn attach_crashed(app: &mut App, key: &str, screen: &str) {
    attach(app, key, screen);
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
    tv.session.as_ref().unwrap().crash();
    tv.launch = Some("launch-1".into());
    app.poll_status();
}

/// As `attach`, with a CLI that goes on after the session is stopped until the `Release` is
/// dropped: what a CLI slow to quit does, with the session's reaper running meanwhile.
pub(crate) fn attach_slow(app: &mut App, key: &str) -> (Sent, Release) {
    let a = app.areas.claude;
    let (session, sent, release) = Session::fake_slow(a.height, a.width);
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
    tv.session = Some(session);
    (sent, release)
}

/// Waits until every stopped session's CLI is reaped: the fakes' reapers end at once, but on a
/// thread, and a test that checks what follows the reap can't race it.
pub(crate) fn reaped(app: &mut App) {
    for reaper in app.tickets.iter_mut().filter_map(|tv| tv.reaper.take()) {
        reaper.wait();
    }
    for (_, reaper) in app.reapers.drain(..) {
        reaper.wait();
    }
}

/// A worktree removal for tickets `names` that runs until the sender returned is dropped.
pub(crate) fn removing(app: &mut App, names: &[&str]) -> std::sync::mpsc::Sender<()> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || while rx.recv().is_ok() {});
    app.removing.push((names.iter().map(|n| n.to_string()).collect(), thread));
    tx
}

/// Draws the App on a screen `w` by `h` and returns it as text, one quoted line per row. The
/// spinner shows its first frame and Help & feedback's bug link the version 0.0.0, which the
/// sidebar draws in the unit tests, so neither changes a snapshot, and links (OSC 8, see
/// `links::mark`) are left out to keep it readable.
pub(crate) fn draw(app: &mut App, w: u16, h: u16) -> String {
    lay_out(app, w, h);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| ui::draw(f, app)).unwrap();
    let named = format!("taskman {}", env!("CARGO_PKG_VERSION"));
    let named_fixed = format!("{:<1$}", "taskman 0.0.0", named.len());
    without_links(&term.backend().to_string())
        .replace(&named, &named_fixed)
        .chars()
        .map(|c| if ui::SPINNER.iter().any(|f| f.starts_with(c)) { '⠋' } else { c })
        .collect()
}

/// The rows of a screen `w` by `h` as its cells hold them, a wide character's second cell left out:
/// what a terminal is sent to draw.
pub(crate) fn cells(app: &mut App, w: u16, h: u16) -> Vec<String> {
    lay_out(app, w, h);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| ui::draw(f, app)).unwrap();
    let screen = term.backend().buffer();
    let row = |y| (0..w).map(|x| screen[(x, y)].symbol()).collect();
    (0..h).map(row).collect()
}

/// As `draw`, followed by where the cursor was put, for a screen that shows one: its row and
/// column, and the cell it's on.
pub(crate) fn draw_cursor(app: &mut App, w: u16, h: u16) -> String {
    use ratatui::backend::Backend as _;
    let text = draw(app, w, h);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| ui::draw(f, app)).unwrap();
    let at = term.backend_mut().get_cursor_position().unwrap();
    let on = term.backend().buffer()[at].symbol().to_string();
    format!("{text}\ncursor at row {}, column {}, on {on:?}\n", at.y, at.x)
}

/// As `draw`, followed by the screen's colours: a letter a cell for each pair of foreground and
/// background (`.` for the terminal's own), and what each letter is.
pub(crate) fn draw_colours(app: &mut App, w: u16, h: u16) -> String {
    let text = draw(app, w, h);
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| ui::draw(f, app)).unwrap();
    let buf = term.backend().buffer();
    let letter = |i: usize| char::from(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"[i]);
    let mut pairs = Vec::new();
    let mut map = String::new();
    for y in 0..h {
        map.push('"');
        for x in 0..w {
            let cell = &buf[(x, y)];
            let pair = (cell.fg, cell.bg);
            if pair == (ratatui::style::Color::Reset, ratatui::style::Color::Reset) {
                map.push('.');
                continue;
            }
            let i = pairs.iter().position(|p| *p == pair).unwrap_or_else(|| {
                pairs.push(pair);
                pairs.len() - 1
            });
            map.push(letter(i));
        }
        map.push_str("\"\n");
    }
    for (i, (fg, bg)) in pairs.iter().enumerate() {
        map.push_str(&format!("{}: {fg:?} on {bg:?}\n", letter(i)));
    }
    format!("{text}\n{map}")
}

fn without_links(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("\x1b]8;") {
        out.push_str(&rest[..start]);
        let end = rest[start..].find('\x07').expect("an OSC 8 sequence ends with BEL");
        rest = &rest[start + end + 1..];
    }
    out + rest
}

/// Makes the App's threads that report back (`sync::Reporter`) panic before their work, as a bug
/// in it would, with the panics kept out of the test's output.
pub(crate) fn panicking(app: &mut App) {
    crate::util::quiet_test_panics();
    app.panics = true;
}

/// Applies the messages the App's threads send until `done`.
pub(crate) fn settle_until(app: &mut App, done: impl Fn(&App) -> bool) {
    while !done(app) {
        settle(app);
    }
}

/// Has `app`'s sessions and threads wake an event loop through `wake`, as `App::new` does.
pub(crate) fn wake_with(app: &mut App, wake: crate::session::Wake) {
    (app.tx, app.rx) = super::sync::Sender::channel(wake.clone());
    app.wake = wake;
}

/// Puts `text` on the clipboard, as a copy does: on a thread, which replies with `Msg::Copied`.
pub(crate) fn copy(app: &mut App, text: &str) {
    app.copy_text(text.into());
}

/// Waits for the next message a thread of the App sends, such as `Msg::Copied`, and applies it.
/// For longer than any step a thread may take gives itself (30 s: `clones::STEP_LIMIT`, git's own).
pub(crate) fn settle(app: &mut App) {
    let msg =
        app.rx.recv_timeout(Duration::from_secs(60)).expect("no message from the App's threads");
    app.tx.send(msg).unwrap();
    app.drain_messages();
}

/// Answers the open form's connection test with `found` as if it had run, without running it: no
/// keychain is asked and no tracker reached. For screens; `events` drives the real check.
pub(crate) fn answer_check(app: &mut App, found: Result<(&str, &str), String>) {
    let found = found.map(|(n, w)| (n.to_string(), w.to_string()));
    let form = match &mut app.mode {
        super::Mode::Settings(s) => &mut s.form,
        super::Mode::Form(f) => f,
        _ => panic!("no form open"),
    };
    form.checking = Some(u64::MAX);
    app.tx
        .send(super::sync::Msg::Checked(u64::MAX, Ok(super::forms::Check::Account(found))))
        .unwrap();
    app.drain_messages();
}

/// Waits for the open project form's listing of what its account can see, and answers it with
/// `got` (key and name of each) as the tracker would; the listing's own thread reaches no tracker.
pub(crate) fn answer_choices(app: &mut App, got: Result<&[(&str, &str)], &str>) {
    let got = got
        .map(|l| {
            l.iter()
                .map(|(k, n)| crate::tracker::Choice { key: k.to_string(), name: n.to_string() })
                .collect()
        })
        .map_err(String::from);
    let mut before = Vec::new();
    loop {
        let msg = app.rx.recv_timeout(Duration::from_secs(10)).expect("nothing listed");
        if let super::sync::Msg::Choices(id, _) = msg {
            before.into_iter().for_each(|m| app.tx.send(m).unwrap());
            app.tx.send(super::sync::Msg::Choices(id, got)).unwrap();
            app.drain_messages();
            return;
        }
        before.push(msg);
    }
}

/// Opens the new project form (`prefix P`) with nothing in Path, as for a taskman started outside a
/// repository: this one was started in taskman's own, or not, wherever the tests run.
pub(crate) fn new_project_form(app: &mut App) {
    app.on_key(ctrl('a'));
    app.on_key(key(KeyCode::Char('P')));
    app.on_key(ctrl('u'));
}

/// The read of the folders in `dir` ends with `got`: their names, a `*` before a repository's, or
/// why it failed. No folder is read in unit tests for what's typed in a form.
pub(crate) fn answer_folders(app: &mut App, dir: &str, got: Result<&[&str], &str>) {
    let got = got.map(super::folders::listing).map_err(String::from);
    let dir = super::projects::expand_tilde(dir).components().collect();
    app.tx.send(super::sync::Msg::Folders(dir, got, true)).unwrap();
    app.drain_messages();
}

/// gh's answer to the listing of its accounts on `host`, as its thread sends it: `logins`, the
/// first the active one. The listing itself never runs gh in unit tests.
pub(crate) fn gh_lists(app: &mut App, host: &str, logins: &[&str]) {
    let accounts = logins
        .iter()
        .enumerate()
        .map(|(i, l)| crate::gh_auth::Account { login: l.to_string(), active: i == 0 })
        .collect();
    app.tx.send(super::sync::Msg::GhAccounts(host.into(), Ok(accounts))).unwrap();
    app.drain_messages();
}

/// `key`'s session, of a project with its own gh account `login`, waits for gh to answer for its
/// token (`App::gh_token_wait`).
pub(crate) fn waits_for_gh_token(app: &mut App, key: &str, login: &str) {
    let i = app.tickets.iter().position(|tv| tv.t.key == key).unwrap();
    let p = app.project_of(&app.tickets[i].t).unwrap();
    app.projects[p].github_account = Some(login.into());
    app.tickets[i].status.state = AgentState::NotStarted;
    assert!(app.gh_token_wait(i));
}

/// gh failing to list its accounts on `host`, saying `e`.
pub(crate) fn gh_lists_failed(app: &mut App, host: &str, e: &str) {
    app.tx.send(super::sync::Msg::GhAccounts(host.into(), Err(e.into()))).unwrap();
    app.drain_messages();
}

/// The toast showing, if any.
pub(crate) fn toast(app: &App) -> Option<&str> {
    app.toast.as_ref().map(|t| t.msg.as_str())
}

/// The URLs the App opened, in order.
pub(crate) type Opened = Arc<std::sync::Mutex<Vec<String>>>;

/// Gives the App a browser that opens nothing and notes each URL it's given; returns them. Without
/// it, an App from `offline` finds no browser.
pub(crate) fn browser(app: &mut App) -> Opened {
    let opened = Opened::default();
    let notes = opened.clone();
    app.open_url = Arc::new(move |url| {
        notes.lock().unwrap().push(url.into());
        true
    });
    opened
}

/// ENG-61's session asks to add agent `name`, which waits for the user.
pub(crate) fn ask_to_add(app: &mut App, name: &str) {
    let req = serde_json::json!({ "repo": "/src/acme", "from": "ENG-61", "reply_by": 0,
        "items": [{ "kind": "agent", "name": name }] });
    let req = serde_json::from_value(req).unwrap();
    app.ask_user(super::Asking { id: "0001".into(), req, closed: false, folder: None });
}

/// Gives the App a notifier that reaches no desktop and notes each notification's text, leaving
/// each to the terminal (`Msg::Notify`); returns them. Without it, an App from `offline` shows
/// none.
pub(crate) fn notifications(app: &mut App) -> Opened {
    let shown = Opened::default();
    let notes = shown.clone();
    app.notifier = Arc::new(move |_, text| {
        notes.lock().unwrap().push(text.into());
        true
    });
    shown
}

/// Makes the App the background service's, with a detach key that reaches no tmux and notes each
/// step it's given; returns them.
pub(crate) fn in_service(
    app: &mut App,
) -> Arc<std::sync::Mutex<Vec<crate::service::detach::Step>>> {
    app.in_service = true;
    app.in_tmux = true;
    let steps = Arc::<std::sync::Mutex<Vec<_>>>::default();
    let notes = steps.clone();
    app.detach_key = Arc::new(move |step| notes.lock().unwrap().push(step));
    steps
}

/// What a fake session was sent, as text.
pub(crate) fn sent(s: &Sent) -> String {
    String::from_utf8_lossy(&s.bytes()).into_owned()
}

#[test]
fn writes_times_the_way_trackers_do() {
    for secs in [0, 59, 3 * HOUR + 30 * MIN, 400 * 24 * HOUR] {
        let back = crate::util::parse_ts(&iso(secs)).unwrap();
        assert!((crate::util::now() - secs - back).abs() <= 1, "{}", iso(secs));
    }
    assert_eq!(crate::util::ago_str(&iso(3 * HOUR + 30 * MIN)), "3h");
}
