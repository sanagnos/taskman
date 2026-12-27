//! Snapshots of the screens users see, drawn from a mock project (`test_support::acme_app`) into a
//! `TestBackend`: what each shows is in `snapshots/`, one file each, reviewed like code. After a
//! change to drawing, `cargo insta review` (or `INSTA_UPDATE=always cargo test`) updates them.
//!
//! Most are 80 by 24, where the sidebar folds and the panels hide; the panels and the agents' board
//! need a wider screen, 160 by 40.

use crate::app::ask::Guard;
use crate::app::test_support::{
    acme_app, answer_folders, ask_to_add, attach, attach_asleep, attach_crashed, attach_ended,
    ctrl, draw, draw_colours, key, long_sidebar, new_project_form, offline,
};
use crate::app::{AgentAsk, AgentState, App, Mode, SettingsItem};
use crate::store::{Cli, Saved};
use crate::worktree::RemoveCheck;
use crossterm::event::KeyCode;
use insta::assert_snapshot;

const SESSION: &str = "\x1b[1m✻ Welcome to Claude Code\x1b[0m\n\n> Add the magic link sign-in\n\n\
● I'll start with the token table.\n\n  ⎿  Wrote src/auth/link.rs\n\n> ";

fn select(app: &mut crate::app::App, key: &str) {
    let i = app.tickets.iter().position(|tv| tv.t.key == key).unwrap();
    app.select(i);
}

#[test]
fn welcome() {
    assert_snapshot!(draw(&mut offline(Saved::default()), 80, 24));
}

/// Narrow: shorter words, so each key stays beside what it does.
#[test]
fn welcome_on_a_narrow_screen() {
    assert_snapshot!(draw(&mut offline(Saved::default()), 60, 20));
}

/// Only Codex is installed: it's what Enter starts, so it's what the screen names.
#[test]
fn welcome_with_only_codex() {
    let mut app = offline(Saved::default());
    app.welcome.found = crate::app::welcome::Found::Cli(crate::store::Cli::Codex);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Neither CLI is installed: what to install, and Enter looks again.
#[test]
fn welcome_with_no_cli() {
    let mut app = offline(Saved::default());
    app.welcome.found = crate::app::welcome::Found::Missing;
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn welcome_with_no_cli_on_a_narrow_screen() {
    let mut app = offline(Saved::default());
    app.welcome.found = crate::app::welcome::Found::Missing;
    assert_snapshot!(draw(&mut app, 60, 20));
}

#[test]
fn welcome_in_tiles() {
    let mut app = offline(Saved::default());
    app.config.layout = crate::store::Layout::Tiles;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Just started by the welcome screen's Enter, with nothing on its screen yet.
#[test]
fn a_first_session_starting() {
    let mut app = offline(Saved::default());
    draw(&mut app, 80, 24);
    let home = crate::store::scratch::dir().join("home");
    std::fs::create_dir_all(&home).unwrap();
    app.welcome.home = Some(home);
    app.welcome.found = crate::app::welcome::Found::Cli(crate::store::Cli::Claude);
    app.welcome.arm();
    app.on_key(crossterm::event::KeyCode::Enter.into());
    app.toast = None;
    attach(&mut app, "home-main", "");
    app.tickets[0].t.cwd = "/home/tester".into();
    insta::assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn welcome_with_a_project() {
    let saved = Saved { tickets: vec![], ..crate::app::test_support::acme() };
    assert_snapshot!(draw(&mut offline(saved), 80, 24));
}

#[test]
fn ticket_with_its_panels() {
    let mut app = acme_app();
    draw(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// A session waits for gh to answer for its project's own account's token, which starts it.
#[test]
fn session_waiting_for_its_gh_token() {
    let mut app = acme_app();
    crate::app::test_support::waits_for_gh_token(&mut app, "ENG-70", "you-work");
    select(&mut app, "ENG-70");
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn ticket_on_a_small_screen() {
    let mut app = acme_app();
    draw(&mut app, 80, 24);
    attach(&mut app, "ENG-52", SESSION);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// On a white terminal: a light selection and footer, hints grey enough to read on white, and the
/// toast amber rather than yellow. Its colours follow the screen.
#[test]
fn ticket_on_a_light_terminal() {
    use crate::theme::{Probe, Setting, Theme};
    let mut app = acme_app();
    let probe = Probe { fg: Some([0; 3]), bg: Some([255; 3]), colorfgbg: None };
    app.theme = Theme::new(Setting::Auto, &probe);
    draw(&mut app, 100, 30);
    attach(&mut app, "ENG-52", SESSION);
    app.toast("Copied 12 characters");
    assert_snapshot!(draw_colours(&mut app, 100, 30));
}

/// Comments hidden with the prefix and `c`: one line says so, where they'd be.
#[test]
fn tracker_panel_with_its_comments_hidden() {
    let mut app = acme_app();
    app.prefs.show_comments = false;
    draw(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    let screen = draw(&mut app, 160, 40);
    assert!(screen.contains("── 2 comments hidden · ctrl+a c shows them ──"), "{screen}");
    assert_snapshot!(screen);
}

/// Its review threads too, as the tracker panel is off.
#[test]
fn pr_panel() {
    let mut app = acme_app();
    app.prefs.show_jira = false;
    draw(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// No PR yet, and the last look for one failed: the label is red, and the panel says why.
#[test]
fn no_pr_after_a_failed_refresh() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.pr.error = Some("gh: error connecting to api.github.com".into());
    tv.pr.fetched_at = crate::app::test_support::ago(30.0);
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// The tracker didn't answer, so the card says it has no title, and how to give it one; the panel
/// says why.
#[test]
fn ticket_without_a_tracker_title() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.jira.data = None;
    tv.jira.error = Some("Linear rejected the API key".into());
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// A title of its own in place of the tracker's on the card; the panel keeps the tracker's.
#[test]
fn ticket_with_a_title_of_its_own() {
    let mut app = acme_app();
    app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-52").unwrap().t.label =
        Some("Login redirect".into());
    assert_snapshot!(draw(&mut app, 160, 40));
}

#[test]
fn ticket_title_form() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(KeyCode::Char('e')));
    assert_snapshot!(draw(&mut app, 100, 30));
}

const UNREACHABLE: &str = "can't reach api.linear.app: no connection (no network, or a VPN, proxy \
     or firewall in the way); taskman tries again on the next refresh";

/// One field has no keys to scroll with, so a window too short for the form loses its top rows
/// for good. The reason is short, so it goes only once the window is about the form's own height.
#[test]
fn a_short_window_keeps_the_reason_above_the_title_field() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    crate::app::test_support::token_failed(&mut app, "the token command failed: op: locked");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.jira.data = None;
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(KeyCode::Char('e')));
    for h in (13..=30).rev() {
        let screen = draw(&mut app, 100, h);
        assert!(
            screen.contains("the token command failed: op: locked. Fix"),
            "{h} rows:\n{screen}"
        );
        assert!(screen.contains("Title") && screen.contains("Enter save"), "{h} rows:\n{screen}");
    }
}

/// A reason that takes two rows needs one row more.
#[test]
fn a_short_window_keeps_a_two_row_reason() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.jira.data = None;
    tv.jira.error = Some(SSO.into());
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(KeyCode::Char('e')));
    let (start, end) = ("⚠  acme/web's organization", "Check settings");
    for h in (14..=30).rev() {
        let screen = draw(&mut app, 100, h);
        assert!(screen.contains(start) && screen.contains(end), "{h} rows:\n{screen}");
    }
    // A row short, the form scrolls it out of view: its top row and the edge row's, both of it.
    let screen = draw(&mut app, 100, 13);
    assert!(!screen.contains(start) && !screen.contains(end), "13 rows:\n{screen}");
    assert!(screen.contains("Title") && screen.contains("Enter save"), "13 rows:\n{screen}");
}

const SSO: &str = "acme/web's organization needs gh's token authorized for its single sign-on; \
     run gh auth refresh -h github.com";

/// A chord in the reason stays whole on any width it's wrapped at.
#[test]
fn the_title_forms_reason_never_splits_its_key() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.jira.data = None;
    tv.jira.error = Some(UNREACHABLE.into());
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(KeyCode::Char('e')));
    for w in 40..=120 {
        let screen = draw(&mut app, w, 30);
        let chord = crate::keys::chord(",");
        assert!(screen.contains(&format!("({chord})")), "{w} columns:\n{screen}");
    }
}

/// The hint's key leads here, so the form says why there's no title.
#[test]
fn ticket_title_form_saying_why_the_tracker_gave_none() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.jira.data = None;
    tv.jira.error = Some(UNREACHABLE.into());
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(KeyCode::Char('e')));
    assert_snapshot!(draw(&mut app, 100, 30));
}

/// The board with what each ticket's own log last saw go by, while it's recent: one it got, one it
/// sent, one `taskman send` carried, and one from long ago that no longer shows.
#[test]
fn agents_board_with_messages() {
    use crate::app::test_support::settle_until;
    use crate::events_log::{self, Direction, Message};
    let mut app = acme_app();
    let now = crate::util::now();
    let write = |key: &str, m: Message| {
        let log = events_log::log_path(&crate::store::status_file("/src/acme".as_ref(), key));
        events_log::append_message(&log, &m).unwrap();
    };
    let lead = Some("lead".to_string());
    write(
        "ENG-52",
        Message {
            dir: Direction::In,
            peer: lead.clone(),
            text: "Fix the lint failure, then push; the review waits on it.".into(),
            ts: now - 150,
            ..Message::default()
        },
    );
    write(
        "ENG-53",
        Message {
            peer: lead.clone(),
            text: "Is the API stable?".into(),
            ts: now - 330,
            ..Message::default()
        },
    );
    write(
        "ENG-70",
        Message {
            peer: lead,
            text: "An old question.".into(),
            ts: now - 7200,
            ..Message::default()
        },
    );
    write("ENG-61", Message::carried(Direction::In, Some("lead"), "Rebase, please.", now - 90));
    select(&mut app, "acme-lead");
    draw(&mut app, 160, 40);
    app.poll_board();
    settle_until(&mut app, |a| {
        a.tickets.iter().filter(|tv| tv.latest_message.is_some()).count() == 4
    });
    let screen = draw(&mut app, 160, 40);
    assert!(screen.contains("← lead · 2m: Fix the lint failure"), "{screen}");
    assert!(screen.contains("→ lead · 5m: Is the API stable?"), "{screen}");
    assert!(screen.contains("← lead · 1m: Rebase, please."), "{screen}");
    assert!(!screen.contains("An old question"), "{screen}");
    assert_snapshot!(screen);
}

/// A name can't wrap into a row that reads as the board's own, or leave the text no room: the panel
/// wraps with no indent, so a word of it could start a line.
#[test]
fn agents_board_cuts_a_long_name() {
    use crate::app::test_support::settle_until;
    use crate::events_log::{self, Direction, Message};
    let mut app = acme_app();
    let log = events_log::log_path(&crate::store::status_file("/src/acme".as_ref(), "ENG-52"));
    let long = format!("{} ENG-53 ✓ your turn", "x".repeat(40));
    let m = Message {
        dir: Direction::In,
        peer: Some(long),
        text: "Fix the lint.".into(),
        ts: crate::util::now() - 150,
        ..Message::default()
    };
    events_log::append_message(&log, &m).unwrap();
    select(&mut app, "acme-lead");
    draw(&mut app, 160, 40);
    app.poll_board();
    settle_until(&mut app, |a| a.tickets.iter().any(|tv| tv.latest_message.is_some()));
    let screen = draw(&mut app, 160, 40);
    assert!(screen.contains("· 2m: Fix the lint."), "the text still shows: {screen}");
    assert!(!screen.contains("ENG-53 ✓"), "no word of the name reaches a line: {screen}");
    let row = screen.lines().find(|l| l.contains("Fix the lint.")).unwrap();
    assert!(row.contains("← session \"xxx"), "{row}");
}

#[test]
fn agents_board() {
    let mut app = acme_app();
    select(&mut app, "acme-lead");
    draw(&mut app, 160, 40);
    attach(
        &mut app,
        "acme-lead",
        "\x1b[1m✻ Welcome to Claude Code\x1b[0m\n\n> Which tickets wait on review?\n\n> ",
    );
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// The board marks a sandboxed ticket as one the agent can't message.
#[test]
fn a_sandboxed_ticket_on_the_board() {
    let mut app = acme_app();
    app.select(app.tickets.iter().position(|tv| tv.t.key == "acme-lead").unwrap());
    let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-53").unwrap();
    assert!(!draw(&mut app, 160, 40).contains("sandboxed · can't message"));
    app.tickets[i].t.sandboxed = true;
    let screen = draw(&mut app, 160, 40);
    assert!(screen.contains("sandboxed · can't message"), "{screen}");
    // With no tickets yet, it promises messages only where a new one would get them.
    app.tickets.retain(|tv| tv.t.agent.is_some());
    app.select(app.tickets.iter().position(|tv| tv.t.key == "acme-lead").unwrap());
    let screen = draw(&mut app, 160, 40);
    assert!(screen.contains("No tickets in this project yet."), "{screen}");
    assert!(screen.contains("this agent can"), "{screen}");
    app.projects[0].sandboxed = true;
    assert!(!draw(&mut app, 160, 40).contains("this agent can"));
}

/// Where `prefix S` can do nothing, neither the menu nor Help lists it.
#[test]
fn the_sandbox_key_is_listed_only_where_it_works() {
    use ratatui::{Terminal, backend::TestBackend};
    let mut app = acme_app();
    app.mode = Mode::Help(Default::default());
    for sandbox in [true, false] {
        let mut t = Terminal::new(TestBackend::new(120, 90)).unwrap();
        let footer = ratatui::layout::Rect::new(0, 89, 120, 1);
        t.draw(|f| super::pane::draw_prefix_menu(f, footer, false, sandbox)).unwrap();
        let menu = t.backend().to_string();
        assert!(menu.contains("restart"), "{menu}");
        assert_eq!(menu.contains("sandbox / normal"), sandbox, "{menu}");
        t.draw(|f| super::dialogs::draw_help(f, &mut app, sandbox)).unwrap();
        let help = t.backend().to_string();
        assert!(help.contains("restart the session"), "{help}");
        assert_eq!(help.contains("restart sandboxed, or normally"), sandbox, "{help}");
    }
}

/// A ticket whose worktree waits for the user's yes to what a sandboxed session committed on the
/// branch it starts from: a wait, with what would run and the key that says yes.
#[test]
fn a_ticket_waits_for_a_look_at_a_sandboxes_commits() {
    let mut app = acme_app();
    let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-70").unwrap();
    let t = &mut app.tickets[i].t;
    (t.cwd, t.branch, t.created_worktree) = (t.repo.clone(), None, false);
    t.pending_worktree = Some(crate::store::PendingWorktree {
        branch: Some("eng-70-work".into()),
        review: true,
        ..Default::default()
    });
    app.worked.push(crate::store::Worked {
        repo: "/src/acme".into(),
        key: "ENG-70".into(),
        branch: "eng-70-work".into(),
        extra: Default::default(),
    });
    app.select(i);
    assert_snapshot!("held_for_a_look", draw(&mut app, 80, 24));
}

/// A dismissed review reads as one on the agents' board, as in the PR panel, not as a comment.
#[test]
fn a_dismissed_review_on_the_board() {
    use crate::github::ReviewState;
    let mut app = acme_app();
    for tv in &mut app.tickets {
        let Some(Some(pr)) = &mut tv.pr.data else { continue };
        for r in pr.reviews.iter_mut().filter(|r| r.state == ReviewState::ChangesRequested) {
            r.state = ReviewState::Dismissed;
        }
    }
    select(&mut app, "acme-lead");
    let screen = draw(&mut app, 160, 40);
    assert!(screen.contains("– sam-okafor dismissed"), "{screen}");
    assert!(!screen.contains("sam-okafor commented"), "{screen}");
}

#[test]
fn ended_session() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// What a CLI printed before it exited, with why it ended over the pane, under the output.
const EXITED: &str = "\x1b[1m✻ Welcome to Claude Code\x1b[0m\n\n> Add the magic link sign-in\n\n\
\x1b[31mAPI Error: 401 OAuth token has expired. Please run /login.\x1b[0m\n";

fn exited(width: u16) -> String {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    draw(&mut app, width, 24);
    attach_ended(&mut app, "ENG-70", EXITED, 1);
    draw(&mut app, width, 24)
}

#[test]
fn exited_session_with_its_output() {
    assert_snapshot!(exited(80));
}

#[test]
fn exited_session_at_40_columns() {
    assert_snapshot!(exited(40));
}

/// Its CLI isn't installed: the pane says what to do, in the words a real failed start gives.
fn start_failed(width: u16) -> String {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    let cmd = portable_pty::CommandBuilder::new("/opt/acme/bin/claude");
    let e = crate::session::Session::spawn(
        cmd.clone(),
        "ENG-70",
        24,
        80,
        crate::store::SCROLLBACK,
        Default::default(),
        Default::default(),
    )
    .err()
    .unwrap();
    let why = crate::session::start_error(&cmd, &e, "Claude Code", "TASKMAN_CLAUDE");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.end = Some(crate::session::End::StartFailed(why));
    draw(&mut app, width, 24)
}

#[test]
fn session_that_did_not_start() {
    assert_snapshot!(start_failed(80));
}

#[test]
fn session_that_did_not_start_at_40_columns() {
    assert_snapshot!(start_failed(40));
}

/// Its reader panicked part-way through the output: the screen as it was left, and the crash.
fn crashed(width: u16) -> String {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    draw(&mut app, width, 24);
    attach_crashed(&mut app, "ENG-70", SESSION);
    draw(&mut app, width, 24)
}

#[test]
fn session_whose_reader_crashed() {
    assert_snapshot!(crashed(80));
}

#[test]
fn session_whose_reader_crashed_at_40_columns() {
    assert_snapshot!(crashed(40));
}

/// A resume refused because Claude runs the conversation in the background.
#[test]
fn session_running_in_claudes_background() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    draw(&mut app, 80, 24);
    let said = "That session is running in the background (a1b2c3d4). Run `claude attach a1b2c3d4` to open it, or `claude stop a1b2c3d4` first to resume it here.";
    attach_ended(&mut app, "ENG-70", said, 1);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// A session scrolled to the top of a history that has dropped rows: under the header's badge,
/// the hint names Claude's transcript.
#[test]
fn session_at_the_top_of_a_trimmed_history() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    draw(&mut app, 80, 24);
    let lines: String =
        (1..=crate::store::SCROLLBACK + 100).map(|n| format!("line {n}\n")).collect();
    attach(&mut app, "ENG-70", &lines);
    let s = app.tickets[app.sel].session.as_ref().unwrap();
    s.scroll(i32::MAX);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// ENG-70 in keyboard scrollback (`ctrl+a PgUp`) on a `w` by `h` screen, its window titled
/// `title`.
fn in_keyboard_scrollback(w: u16, h: u16, title: &str) -> String {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    draw(&mut app, w, h);
    let lines: String = (1..=100).map(|n| format!("line {n}\r\n")).collect();
    attach(&mut app, "ENG-70", &format!("\x1b]0;{title}\x07{lines}"));
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::PageUp));
    draw(&mut app, w, h)
}

/// Keyboard scrollback: how far back in the header, in place of the folder, and the keys in the
/// footer beside the waiting count; none of it over the session's rows.
#[test]
fn session_in_keyboard_scrollback() {
    assert_snapshot!(in_keyboard_scrollback(80, 24, ""));
}

/// At 60 columns, under a long window title: the title is cut for the badge, and the footer
/// keeps the keys that matter most.
#[test]
fn session_in_keyboard_scrollback_at_60_columns() {
    let title = "Refactor the session pane's header and footer layout";
    assert_snapshot!(in_keyboard_scrollback(60, 24, title));
}

/// A pane too narrow for the whole badge shows the short one.
#[test]
fn a_narrow_pane_shows_the_short_badge() {
    let screen = in_keyboard_scrollback(40, 24, "");
    let header = screen.lines().next().unwrap();
    assert!(header.contains("ENG-70") && header.contains(" ↑ 21 · Esc "), "{screen}");
}

/// Short of room, scrollback's footer shortens the waiting count as the usual footer does.
#[test]
fn scrollback_footer_shortens_the_waiting_count() {
    let footer = |w| in_keyboard_scrollback(w, 24, "").lines().last().unwrap().to_string();
    assert!(footer(50).ends_with(" ▲ 2 need you \""), "{}", footer(50));
    assert!(footer(40).ends_with(" ▲ 2 \""), "{}", footer(40));
}

/// An ended session scrolled back: Enter resumes it, so the badge says that.
#[test]
fn ended_session_scrolled_back() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    draw(&mut app, 80, 24);
    let lines: String = (1..=100).map(|n| format!("line {n}\r\n")).collect();
    attach_ended(&mut app, "ENG-70", &lines, 0);
    app.tickets[app.sel].session.as_ref().unwrap().scroll(10);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// An emoji VS16 widens, printed in the pane's bottom-right cell, wraps to the start of a new row,
/// whole, and a letter can then be printed at the end of the row above.
#[test]
fn session_with_an_emoji_widened_in_its_last_cell() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    draw(&mut app, 80, 24);
    attach(&mut app, "ENG-70", "\x1b[999;999H\x1b[D-\u{26a0}\u{fe0f} after\x1b[A\x1b[999Ce");
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Its owner lock couldn't be taken, so the session didn't start.
#[test]
fn session_without_its_lock() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.lock_error = Some(
        "~/.local/state/taskman/status/acme-0123abcd/ENG-70.owner: Permission denied (os error 13)"
            .into(),
    );
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Its worktree was removed outside taskman, so the session didn't start.
#[test]
fn session_whose_worktree_is_gone() {
    let mut app = acme_app();
    select(&mut app, "ENG-70");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    tv.gone = Some(crate::app::Gone::Worktree);
    tv.status.state = crate::app::AgentState::Exited;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Its project's folder was moved, so the agent's session didn't start.
#[test]
fn session_whose_project_folder_is_gone() {
    let mut app = acme_app();
    select(&mut app, "acme-lead");
    let tv = app.tickets.iter_mut().find(|tv| tv.t.agent.as_deref() == Some("lead")).unwrap();
    tv.gone = Some(crate::app::Gone::Project);
    tv.status.state = crate::app::AgentState::Exited;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// A sidebar longer than the screen, from the top: the last row counts the cards below, with ●
/// as one of them needs you.
#[test]
fn long_sidebar_from_the_top() {
    assert_snapshot!(draw(&mut long_sidebar(20), 160, 40));
}

/// Scrolled to its last card: the top row counts the cards above, and the folded project below is
/// the one entry hidden.
#[test]
fn long_sidebar_at_its_last_card() {
    let mut app = long_sidebar(20);
    draw(&mut app, 160, 40);
    select(&mut app, "ENG-90");
    assert_snapshot!(draw(&mut app, 160, 40));
}

#[test]
fn folded_long_sidebar_from_the_top() {
    assert_snapshot!(draw(&mut long_sidebar(20), 80, 24));
}

#[test]
fn folded_long_sidebar_at_its_last_card() {
    let mut app = long_sidebar(20);
    draw(&mut app, 80, 24);
    select(&mut app, "ENG-90");
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Every project folded with `ctrl+a Z`: acme's header keeps the ● of ENG-53, which needs you.
#[test]
fn every_project_folded() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('Z')));
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// Sets the state of the session with `key`, without selecting it (which would unfold its
/// project).
fn set_state(app: &mut crate::app::App, key: &str, state: AgentState) {
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
    tv.status.state = state;
}

/// notes is folded and notes-writer working: its header shows the working cards' spinner.
#[test]
fn folded_project_with_a_working_session() {
    let mut app = acme_app();
    set_state(&mut app, "notes-writer", AgentState::Working);
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// acme folded, ENG-61 working and ENG-53 needing you: the ● wins over the spinner.
#[test]
fn folded_project_with_a_working_and_a_waiting_session() {
    let mut app = acme_app();
    app.projects[0].collapsed = true;
    set_state(&mut app, "notes-writer", AgentState::Idle);
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// The cards below the view: none needs you and ENG-90 is working, so the edge row spins.
#[test]
fn folded_long_sidebar_with_a_working_card_below() {
    let mut app = long_sidebar(20);
    set_state(&mut app, "ENG-90", AgentState::Working);
    set_state(&mut app, "notes-writer", AgentState::Idle);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Move mode: the card steps down one place, and the footer says how to go on.
#[test]
fn moving_a_card_with_the_keys() {
    let mut app = acme_app();
    draw(&mut app, 160, 40);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('}')));
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// Moving a project: every project is folded, the one that moves marked.
#[test]
fn moving_a_project_with_the_keys() {
    let mut app = acme_app();
    draw(&mut app, 160, 40);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('}')));
    app.on_key(key(KeyCode::Char('p')));
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// A card dragged: dimmed where it stands, the landing line under ENG-61, the footer's words.
#[test]
fn dragging_a_card() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let mut app = acme_app();
    draw(&mut app, 160, 40);
    let rows = |app: &crate::app::App, key: &str| {
        let i = app.tickets.iter().position(|tv| tv.t.key == key).unwrap();
        app.sidebar_hits.iter().find(|(_, h)| *h == crate::app::Hit::Ticket(i)).unwrap().0
    };
    let (from, to) = (rows(&app, "ENG-52"), rows(&app, "ENG-61"));
    let mouse = |app: &mut crate::app::App, kind, y| {
        app.on_mouse(MouseEvent { kind, column: 3, row: y, modifiers: KeyModifiers::NONE });
        draw(app, 160, 40)
    };
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), from.y);
    let screen = mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to.bottom() - 1);
    assert_snapshot!(screen);
}

#[test]
fn prefix_menu() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// In the background service, `q` quits or detaches.
#[test]
fn prefix_menu_in_the_service() {
    let mut app = acme_app();
    crate::app::test_support::in_service(&mut app);
    app.on_key(crate::app::test_support::ctrl('a'));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// The menu is sized to the whole screen: narrower, a row that doesn't fit goes on under its
/// first command.
#[test]
fn prefix_menu_at_60_columns() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    assert_snapshot!(draw(&mut app, 60, 24));
}

#[test]
fn prefix_menu_at_50_columns() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    assert_snapshot!(draw(&mut app, 50, 24));
}

/// Too short for the menu, its last rows are cut; the footer still names Help.
#[test]
fn prefix_menu_on_a_short_screen() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    let screen = draw(&mut app, 80, 10);
    assert!(screen.contains("? help · Esc cancels"), "{screen}");
    assert_snapshot!(screen);
}

/// Help whole, tall enough not to scroll: every key and the whole legend, its lines wrapped
/// rather than cut at 80 columns.
#[test]
fn help() {
    let mut app = acme_app();
    app.mode = Mode::Help(Default::default());
    let screen = draw(&mut app, 80, 76);
    assert!(screen.contains("Press any key to close."), "{screen}");
    assert_snapshot!(screen);
}

/// Wide enough, the legend is two to a row.
#[test]
fn help_on_a_wide_screen() {
    let mut app = acme_app();
    app.mode = Mode::Help(Default::default());
    let screen = draw(&mut app, 120, 68);
    assert!(screen.contains("Press any key to close."), "{screen}");
    assert_snapshot!(screen);
}

/// On a short screen Help scrolls; End shows its last rows, the legend's end among them.
#[test]
fn help_scrolled_to_its_end() {
    let mut app = acme_app();
    app.mode = Mode::Help(Default::default());
    draw(&mut app, 80, 24);
    app.on_key(key(KeyCode::End));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Narrower than its text, Help wraps each key's words under its own column and puts the legend
/// one to a row.
#[test]
fn help_at_60_columns() {
    let mut app = acme_app();
    app.mode = Mode::Help(Default::default());
    assert_snapshot!(draw(&mut app, 60, 24));
}

#[test]
fn quit_dialog() {
    let mut app = acme_app();
    app.mode = Mode::ConfirmQuit;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Quitting cuts short the turns under way and the questions waiting, so the dialog names their
/// sessions; those with nothing under way, or no CLI running, aren't named.
#[test]
fn quit_dialog_names_the_turns_it_cuts_short() {
    let mut app = acme_app();
    draw(&mut app, 80, 24);
    let mut set = |key: &str, state| {
        attach(&mut app, key, "");
        let i = app.tickets.iter().position(|tv| tv.t.key == key).unwrap();
        app.tickets[i].status.state = state;
    };
    set("ENG-52", AgentState::Working);
    set("ENG-53", AgentState::Needs);
    set("ENG-61", AgentState::Done);
    app.mode = Mode::ConfirmQuit;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// In the background service, the quit dialog offers to detach first.
#[test]
fn quit_dialog_in_the_service() {
    let mut app = acme_app();
    crate::app::test_support::in_service(&mut app);
    app.mode = Mode::ConfirmQuit;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// A closed ticket's worktree is still being removed: quitting waits for it, and says so.
#[test]
fn quit_dialog_waiting_for_a_worktree_removal() {
    let mut app = acme_app();
    let _removal = crate::app::test_support::removing(&mut app, &["ENG-48"]);
    app.mode = Mode::ConfirmQuit;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// `prefix R` on a session that's working asks first, saying what restarting cuts short.
#[test]
fn restart_dialog_while_working() {
    let mut app = acme_app();
    let i = app.sel;
    app.tickets[i].status.state = AgentState::Working;
    app.mode = Mode::ConfirmRestart(("/src/acme".into(), "ENG-52".into()));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// ENG-53 needs the user: restarting leaves what it asked unanswered.
#[test]
fn restart_dialog_while_it_needs_you() {
    let mut app = acme_app();
    app.mode = Mode::ConfirmRestart(("/src/acme".into(), "ENG-53".into()));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// `prefix t` on a session that's working asks as `prefix R` does.
#[test]
fn hand_off_dialog_while_working() {
    let mut app = acme_app();
    let i = app.sel;
    app.tickets[i].status.state = AgentState::Working;
    app.mode = Mode::ConfirmHandOff(("/src/acme".into(), "ENG-52".into()));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// `prefix S` on a ticket in a worktree: what restarting it sandboxed does, held while its
/// worktree has a file that isn't committed, said with what to do.
#[test]
fn switch_dialog_held_by_an_untracked_file() {
    let mut app = acme_app();
    let check = RemoveCheck {
        path: "/src/acme-ENG-52".into(),
        problems: vec!["1 untracked file".into()],
        branch: None,
        kept_branch: None,
        head: "0123456".into(),
        ignored: Vec::new(),
        unpushed: false,
        on: Some("eng-52-login".into()),
        keeps_branch: Some("eng-52-login".into()),
    };
    app.mode = Mode::ConfirmSwitch(Box::new(crate::app::switch::SwitchAsk {
        id: ("/src/acme".into(), "ENG-52".into()),
        n: 1,
        sandboxed: true,
        check: Some(Ok(check)),
        worktree: true,
        says: vec![
            "Its worktree /src/acme-ENG-52 is removed, its branch eng-52-login kept, and a clone \
             of its own is made on eng-52-login."
                .into(),
            "Its conversation starts fresh, in the new folder.".into(),
        ],
        view: Default::default(),
    }));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// acme has tickets and agents both, counted apart.
#[test]
fn delete_project_dialog() {
    let mut app = acme_app();
    app.mode = Mode::ConfirmDeleteProject(0);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Inside tmux, a hand-off offers a new window with the command that resumes the session.
#[test]
fn tmux_offer() {
    let mut app = acme_app();
    app.mode = Mode::OfferTmux(("/src/acme".into(), "ENG-52".into()));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Turning Sandbox on, or choosing a session sandboxed, offers to make what Claude Code's folder
/// lacks and to keep its links, which have a key of their own; or the one, when that's all there
/// is.
#[cfg(target_os = "linux")]
#[test]
fn sandbox_config_offer() {
    let mut app = acme_app();
    let offer = |absent: Vec<&'static str>, links: &[(&str, &str)]| {
        Mode::OfferConfig(Box::new(crate::app::ConfigOffer {
            repo: "/src/acme".into(),
            cfg: "/home/tester/.claude".into(),
            absent,
            links: links.iter().map(|(n, t)| (n.into(), t.into())).collect(),
            first: false,
            guard: Guard::new(false),
            view: Default::default(),
            seen: Default::default(),
        }))
    };
    let lacks = vec!["CLAUDE.md", "agents", "keybindings.json", "ide"];
    let links = [("skills", "../dotfiles/skills"), ("agents", "../dotfiles/agents")];
    app.mode = offer(lacks.clone(), &links);
    // The frame that first shows them all asks for the one that says y keeps them.
    app.take_redraw();
    assert!(draw(&mut app, 100, 40).contains("Enter more"));
    assert!(app.dirty.load(std::sync::atomic::Ordering::Relaxed));
    assert_snapshot!("sandbox_config_offer", draw(&mut app, 100, 40));
    app.mode = offer(lacks, &[]);
    assert_snapshot!("sandbox_config_offer_no_links", draw(&mut app, 100, 30));
    // For a session of a project whose default is off: one kept before says something else now.
    app.projects[0].sandbox_links = vec![("skills".into(), "../dotfiles/old".into())];
    app.mode = offer(Vec::new(), &links[..1]);
    let Mode::OfferConfig(offer) = &mut app.mode else { unreachable!() };
    offer.first = true;
    draw(&mut app, 100, 30);
    assert_snapshot!("sandbox_config_offer_for_a_session", draw(&mut app, 100, 30));
}

/// On an 80x24 terminal, and on a shorter one with more links than fit, the offer's question,
/// note and keys stay on screen, and the list between them scrolls, saying what's below.
#[cfg(target_os = "linux")]
#[test]
fn sandbox_config_offer_on_small_terminals() {
    let mut app = acme_app();
    let offer = |links: Vec<(std::ffi::OsString, std::path::PathBuf)>| {
        Mode::OfferConfig(Box::new(crate::app::ConfigOffer {
            repo: "/src/acme".into(),
            cfg: "/home/tester/.claude".into(),
            absent: vec!["CLAUDE.md", "agents", "keybindings.json", "ide"],
            links,
            first: false,
            guard: Guard::new(false),
            view: Default::default(),
            seen: Default::default(),
        }))
    };
    let shows_all_but_the_list = |screen: &str| {
        assert!(screen.contains("Make what ~/.claude lacks, and keep its links?"), "{screen}");
        assert!(screen.contains("Keep these links only if you made them."), "{screen}");
        assert!(screen.contains("Enter more   Esc don't keep"), "{screen}");
        assert!(screen.contains("Nothing there is changed or replaced."), "{screen}");
    };
    // `sandbox_config_offer`'s, which takes more rows than 80x24 has.
    let links = ["skills", "agents"].map(|n| (n.into(), format!("../dotfiles/{n}").into()));
    app.mode = offer(links.into());
    let screen = draw(&mut app, 80, 24);
    shows_all_but_the_list(&screen);
    assert!(screen.contains("more lines"), "{screen}");
    assert_snapshot!("sandbox_config_offer_80x24", screen);
    let many =
        (0..12).map(|n| (format!("link{n}").into(), format!("../dotfiles/{n}").into())).collect();
    app.mode = offer(many);
    let screen = draw(&mut app, 80, 18);
    shows_all_but_the_list(&screen);
    assert!(screen.contains("more lines"), "{screen}");
    assert_snapshot!("sandbox_config_offer_short", screen);
}

/// `prefix l`: the ticket's links from its panels, then the session's, newest first; a link
/// that doesn't open in a browser is dimmed and says it can be copied.
#[test]
fn links_list() {
    let mut app = acme_app();
    draw(&mut app, 100, 40);
    let output = "> Deploy the preview\n\n● Deployed to https://preview.example.com/eng-52\n\n  \
                  Logs: \x1b]8;;file:///src/acme-ENG-52/deploy.log\x1b\\deploy.log\x1b]8;;\x1b\\\n\n  \
                  See \x1b]8;;https://docs.example.com/deploys\x1b\\the deploy guide\x1b]8;;\x1b\\\n";
    attach(&mut app, "ENG-52", output);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('l')));
    assert!(matches!(app.mode, Mode::Links(_)));
    assert_snapshot!(draw(&mut app, 100, 40));
}

#[test]
fn close_dialog_offering_to_remove_the_worktree() {
    let mut app = acme_app();
    app.close_check = Some(RemoveCheck {
        path: "/src/acme-ENG-52".into(),
        problems: Vec::new(),
        branch: Some("eng-52-login".into()),
        kept_branch: None,
        head: "0123456".into(),
        ignored: Vec::new(),
        unpushed: false,
        on: None,
        keeps_branch: None,
    });
    app.mode = Mode::ConfirmClose;
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn close_dialog_offering_to_delete_ignored_files() {
    let mut app = acme_app();
    app.close_check = Some(RemoveCheck {
        path: "/src/acme-ENG-52".into(),
        problems: Vec::new(),
        branch: Some("eng-52-login".into()),
        kept_branch: None,
        head: "0123456".into(),
        ignored: [".env", "data.db", "notes/", "uploads/"].map(String::from).to_vec(),
        unpushed: false,
        on: None,
        keeps_branch: None,
    });
    app.mode = Mode::ConfirmClose;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// A sandboxed ticket's close keeps its clone, once ready, and says so rather than what it says of
/// a worktree; one still being made holds no work.
#[test]
fn close_dialog_for_a_sandboxed_clone() {
    for stage in [crate::clone::Stage::Ready, crate::clone::Stage::Cloning] {
        let mut app = acme_app();
        let i = app.sel;
        let mut r = crate::clone::tests::record(stage);
        r.owner.repo = app.tickets[i].t.repo.clone();
        app.tickets[i].t.clone_id = Some(r.id.clone());
        app.clones.push(r);
        app.mode = Mode::ConfirmClose;
        insta::with_settings!({ snapshot_suffix => format!("{stage:?}").to_lowercase() }, {
            assert_snapshot!(draw(&mut app, 80, 24));
        });
    }
}

/// A sandboxed ticket whose clone's record is gone: its close says the folder stays as it is,
/// never that it's taken away.
#[test]
fn close_dialog_for_a_clone_whose_record_is_gone() {
    let mut app = acme_app();
    let i = app.sel;
    app.tickets[i].t.clone_id = Some("0123456789abcdef".into());
    app.tickets[i].t.cwd = "/src/acme-ENG-52".into();
    app.mode = Mode::ConfirmClose;
    let screen = draw(&mut app, 100, 30);
    let flat = screen.replace(['│', '┃'], " ").split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("Its sandboxed clone's record is gone"), "{screen}");
    assert!(flat.contains("/src/acme-ENG-52"), "{screen}");
    assert!(!flat.contains("taken away"), "{screen}");
}

#[test]
fn close_dialog_keeping_a_worktree_it_could_not_check() {
    let mut app = acme_app();
    app.close_unchecked = Some(
        "git worktree failed: not a git repository (or any of the parent directories): .git".into(),
    );
    app.mode = Mode::ConfirmClose;
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn close_dialog_checking_the_worktree() {
    let mut app = acme_app();
    app.close_checking = Some((1, ("/src/acme".into(), "ENG-52".into())));
    app.mode = Mode::ConfirmClose;
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn close_dialog_keeping_the_worktree() {
    let mut app = acme_app();
    app.close_check = Some(RemoveCheck {
        path: "/src/acme-ENG-52".into(),
        problems: vec!["2 uncommitted files".into(), "1 commit not pushed".into()],
        branch: None,
        kept_branch: None,
        head: "0123456".into(),
        ignored: vec![".env".into()],
        unpushed: false,
        on: None,
        keeps_branch: None,
    });
    app.mode = Mode::ConfirmClose;
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Opens the approval dialog for a `taskman add` request with these `items`.
fn ask(app: &mut crate::app::App, from: &str, items: &serde_json::Value) {
    let req = serde_json::from_value(serde_json::json!({
        "repo": "/src/acme", "from": from, "reply_by": 0, "items": items,
    }))
    .unwrap();
    let ask = AgentAsk {
        id: "0001".into(),
        req,
        open: false,
        guard: Guard::new(false),
        closed: false,
        project: None,
        view: Default::default(),
        seen: Default::default(),
    };
    app.mode = Mode::ConfirmAgent(Box::new(ask));
}

fn ask_for_agent(app: &mut crate::app::App, role: &str) {
    ask(app, "✦ lead", &serde_json::json!([{ "kind": "agent", "name": "tester", "role": role }]));
}

#[test]
fn agent_approval() {
    let mut app = acme_app();
    ask_for_agent(&mut app, "Run the test suite on each PR and report failures");
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn fork_approval() {
    let mut app = acme_app();
    let item = serde_json::json!([{
        "kind": "agent", "name": "deep-dive", "fork": "ENG-52", "role": "Dig into the flaky login tests"
    }]);
    ask(&mut app, "✦ lead", &item);
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn fork_form() {
    let mut app = acme_app();
    let i = app.tickets.iter().position(|tv| tv.t.key == "acme-lead").unwrap();
    app.tickets[i].t.session_id = Some("sid-lead".into());
    crate::store::Cli::Claude.leave_transcript("sid-lead");
    app.sel = i;
    app.on_key(ctrl('a'));
    app.on_key(key(KeyCode::Char('f')));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// A role longer than the dialog has room for: the question, the note and the keys stay, and
/// the role scrolls between them, every row of it behind the quote bar.
fn long_role() -> String {
    let para = "Review every pull request in the acme repository and report findings to the lead. ";
    let role = format!("{}\n\n{}", para.repeat(4).trim(), para.repeat(4));
    role.chars().take(600).collect()
}

#[test]
fn agent_approval_with_a_long_role() {
    let mut app = acme_app();
    ask_for_agent(&mut app, &long_role());
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn agent_approval_with_a_long_role_scrolled_to_the_end() {
    let mut app = acme_app();
    ask_for_agent(&mut app, &long_role());
    draw(&mut app, 80, 24);
    app.guard().unwrap().quiet();
    app.on_key(key(KeyCode::End));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// A session's `taskman add --new`: the title and description in full, behind the quote bar,
/// since the tracker publishes them under the user's account.
#[test]
fn new_ticket_approval() {
    let mut app = acme_app();
    let description = "The build fails on CI:\n\nAPI_KEY=sk-mock-123";
    let new =
        serde_json::json!({ "kind": "new", "title": "Build log", "description": description });
    ask(&mut app, "✦ lead", &serde_json::json!([new]));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// A description longer than the dialog shows: it scrolls between the question and the keys,
/// and past `NEW_SHOWN` characters it says how many are left out.
#[test]
fn new_ticket_approval_with_a_long_description() {
    let mut app = acme_app();
    let description = "Steps to reproduce the failure. ".repeat(30);
    let new =
        serde_json::json!({ "kind": "new", "title": "Flaky test", "description": description });
    ask(&mut app, "ENG-52", &serde_json::json!([new]));
    assert_snapshot!(draw(&mut app, 80, 24));
    app.on_key(key(KeyCode::End));
    assert_snapshot!(
        "new_ticket_approval_with_a_long_description_scrolled_to_the_end",
        draw(&mut app, 80, 24)
    );
}

/// A session's `taskman posts add decision`: all of the text it would post, behind the quote bar.
#[test]
fn decision_approval() {
    let mut app = acme_app();
    let text = "API errors are always JSON, never HTML.\n\nEnter approve   Esc decline";
    let item =
        |text: &str| serde_json::json!([{ "kind": "decision", "by": "ENG-61", "text": text }]);
    ask(&mut app, "ENG-61", &item(text));
    assert_snapshot!(draw(&mut app, 80, 24));
    // The longest there is scrolls on a small screen.
    let long = "Releases go out on Tuesdays, once the tests pass. ".repeat(20);
    ask(&mut app, "ENG-61", &item(long.trim()));
    draw(&mut app, 60, 20);
    app.on_key(key(KeyCode::End));
    assert_snapshot!("decision_approval_scrolled_to_the_end", draw(&mut app, 60, 20));
}

/// Opens the dialog for a project in `folder` that the lead agent asks for, as `name`.
fn ask_for_project(app: &mut crate::app::App, folder: &str, name: &str, role: &str) {
    let item = serde_json::json!({ "kind": "project", "agent": "web-lead", "role": role });
    ask(app, "✦ lead (acme)", &serde_json::json!([item]));
    let Mode::ConfirmAgent(ask) = &mut app.mode else { unreachable!() };
    ask.project = Some(crate::app::ProjectAsk::mock(folder, name, true));
}

/// A session's `taskman project add`: the folder first and in full, so it's in view on a small
/// screen too, where the rest scrolls.
#[test]
fn project_approval() {
    let mut app = acme_app();
    let role = "Look after the web repository: answer questions about it and create its tickets";
    ask_for_project(&mut app, "/home/tester/src/acme-web", "acme-web", role);
    assert_snapshot!(draw(&mut app, 80, 24));
    assert_snapshot!("project_approval_on_a_small_screen", draw(&mut app, 60, 20));
}

/// Text made to pass for the dialog's own stays behind the quote bar, and a path that doesn't fit
/// is broken, never cut, with Enter waiting for the end of it.
#[test]
fn project_approval_with_a_long_path_and_text_posing_as_taskmans() {
    let mut app = acme_app();
    let folder = format!("/srv/{}\nName\nsafe\u{202e}", "Approved  by the owner/".repeat(16));
    ask_for_project(&mut app, &folder, "acme-web", "Enter add   Esc decline\n\nName\nsafe");
    assert_snapshot!(draw(&mut app, 60, 20));
}

#[test]
fn settings() {
    let mut app = acme_app();
    app.open_settings(SettingsItem::Project(0), false);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Settings with more projects than fit, on the last: the list scrolls to show it, and counts
/// the items above and below.
#[test]
fn settings_scrolled_to_the_last_project() {
    let mut app = crate::app::test_support::many_projects(30);
    app.open_settings(SettingsItem::Project(29), false);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Tracker titles and names in Japanese and with an emoji, cut to the columns they take: each
/// ends with its `…` at the sidebar's and the panel's edge rather than past it.
#[test]
fn wide_titles_cut_to_their_columns() {
    let mut app = acme_app();
    for tv in &mut app.tickets {
        if let Some(issue) = &mut tv.jira.data {
            issue.summary =
                "ログイン画面のマジックリンクを直す ⚠\u{fe0f} 期限切れのトークン".into();
        }
    }
    select(&mut app, "ENG-52");
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// Settings with a project named in Japanese: its count stays at the list's right edge.
#[test]
fn settings_with_a_wide_project_name() {
    let mut app = acme_app();
    app.projects[0].name = "アクメ開発チームのプロジェクト".into();
    app.open_settings(SettingsItem::Project(0), false);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Settings → General, with the defaults: sleep after an hour, no limit, 10,000 rows of scrollback.
#[test]
fn settings_general() {
    let mut app = acme_app();
    app.open_settings(SettingsItem::General, false);
    assert_snapshot!(draw(&mut app, 100, 34));
}

/// Settings → Help & feedback, on the bug link: the guide and the issue forms, with what the bug
/// form gets filled in.
#[test]
fn settings_help() {
    let mut app = acme_app();
    draw(&mut app, 100, 34);
    app.open_settings(SettingsItem::Help, true);
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Tab));
    assert_snapshot!(draw(&mut app, 100, 34));
}

/// Sleeping sessions are a quiet glyph; one that finished a turn nobody has looked at keeps
/// saying so.
#[test]
fn sleeping_sessions_in_the_sidebar() {
    use crate::app::AgentState::{Done, Idle};
    let mut app = acme_app();
    for (key, state, seen) in
        [("ENG-53", Idle, true), ("ENG-61", Done, false), ("ENG-70", Done, true)]
    {
        let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
        tv.session = None;
        (tv.status.state, tv.status.seen, tv.asleep) = (state, seen, true);
    }
    assert_snapshot!(draw(&mut app, 160, 40));
}

#[test]
fn add_form() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('n')));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// The form on the name of an agent closed with a chat in `Codex`, last written 3 hours ago.
fn add_form_with_an_old_chat() -> App {
    let mut app = acme_app();
    let written = Cli::Codex.leave_transcript("sid-main");
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 3600 + 1800);
    std::fs::File::options().write(true).open(written).unwrap().set_modified(then).unwrap();
    app.projects[0].closed_agents.push(crate::store::ClosedAgent {
        name: "main".into(),
        session_id: "sid-main".into(),
        cli: Cli::Codex,
        role: Some("Coordinate the tickets".into()),
        prompt_snapshot_off: false,
        extra: Default::default(),
    });
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('n')));
    "main".chars().for_each(|c| app.on_key(key(KeyCode::Char(c))));
    app.on_key(key(KeyCode::Down));
    app
}

#[test]
fn add_form_offering_an_old_chat() {
    assert_snapshot!(draw(&mut add_form_with_an_old_chat(), 100, 30));
}

#[test]
fn add_form_resuming_an_old_chat() {
    let mut app = add_form_with_an_old_chat();
    app.on_key(key(KeyCode::Right));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Closing an agent says how to go on with its chat, in the Add form's words.
#[test]
fn close_dialog_for_an_agent() {
    let mut app = acme_app();
    let i = app.tickets.iter().position(|tv| tv.t.key == "acme-lead").unwrap();
    app.select(i);
    app.tickets[i].t.session_id = Some("sid-lead".into());
    Cli::Claude.leave_transcript("sid-lead");
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('x')));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// On a white terminal the focused label, like the selected card, is a dark teal rather than
/// cyan, which is too faint to read on white.
#[test]
fn add_form_on_a_light_terminal() {
    use crate::theme::{Probe, Setting, Theme};
    let mut app = acme_app();
    let probe = Probe { fg: Some([0; 3]), bg: Some([255; 3]), colorfgbg: None };
    app.theme = Theme::new(Setting::Auto, &probe);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('n')));
    assert_snapshot!(draw_colours(&mut app, 80, 24));
}

/// A name too long for the form, the cursor moved into it: the value scrolls to show the cursor,
/// cut either side.
#[test]
fn add_form_editing_a_long_name() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('n')));
    let name = "reviewer for the release notes of every acme web app, its docs site and the guide";
    name.chars().for_each(|c| app.on_key(key(KeyCode::Char(c))));
    app.on_key(key(KeyCode::Home));
    (0..70).for_each(|_| app.on_key(key(KeyCode::Right)));
    assert_snapshot!(crate::app::test_support::draw_cursor(&mut app, 80, 24));
}

/// An agent's role wraps; the cursor is on the line it's in.
#[test]
fn add_form_editing_a_role() {
    let mut app = acme_app();
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('n')));
    // Past CLI to Role.
    for _ in 0..2 {
        app.on_key(key(KeyCode::Down));
    }
    let role = "Review every pull request on the acme web app for missing tests and unclear names, \
        and say what to change in a comment";
    role.chars().for_each(|c| app.on_key(key(KeyCode::Char(c))));
    (0..30).for_each(|_| app.on_key(key(KeyCode::Left)));
    assert_snapshot!(crate::app::test_support::draw_cursor(&mut app, 80, 24));
}

/// Branch's presets, listed under it while it's focused, one highlighted with ↓.
#[test]
fn project_settings_branch_presets() {
    let mut app = acme_app();
    app.open_settings(SettingsItem::Project(0), true);
    crate::app::test_support::answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    for _ in 0..20 {
        let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
        if s.form.fields[s.form.focus].label == "Branch" {
            break;
        }
        app.on_key(crate::app::test_support::key(KeyCode::Tab));
    }
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Down));
    assert_snapshot!(crate::app::test_support::draw_cursor(&mut app, 120, 40));
}

/// A project's form on a choice, New tickets, and on a text field, Workspace: the dialog is as
/// big and the keys in the same place, though a choice's keys take a row more at this width.
#[test]
fn project_settings_on_a_choice_and_on_a_text_field() {
    let mut app = acme_app();
    app.open_settings(SettingsItem::Project(0), true);
    crate::app::test_support::answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    crate::app::test_support::gh_lists(&mut app, "github.com", &["you", "you-work"]);
    for label in ["New tickets", "Workspace"] {
        for _ in 0..20 {
            let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
            if s.form.fields[s.form.focus].label == label {
                break;
            }
            app.on_key(key(KeyCode::Tab));
        }
        let name = format!("project_settings_on_{}", label.to_lowercase().replace(' ', "_"));
        assert_snapshot!(name, draw(&mut app, 100, 50));
    }
}

/// A project's own gh account, picked among the accounts gh listed on its host.
#[test]
fn project_settings_gh_account() {
    let mut app = acme_app();
    app.projects[0].github_account = Some("you-work".into());
    app.open_settings(SettingsItem::Project(0), true);
    crate::app::test_support::answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    crate::app::test_support::gh_lists(&mut app, "github.com", &["you", "you-work"]);
    for _ in 0..20 {
        let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
        if s.form.fields[s.form.focus].label == "gh account" {
            break;
        }
        app.on_key(crate::app::test_support::key(KeyCode::Tab));
    }
    assert_snapshot!(crate::app::test_support::draw_cursor(&mut app, 120, 40));
}

/// A sandboxed project's settings, at its Sessions section: the hint, and what else its sessions
/// may read and reach.
#[test]
fn project_settings_sandboxed() {
    let mut app = acme_app();
    crate::app::test_support::sandbox_all(&mut app, 0);
    app.projects[0].sandbox_readable = vec!["~/notes".into()];
    app.projects[0].sandbox_hosts = vec!["git.example.com:8443".into(), "10.0.0.2".into()];
    app.open_settings(SettingsItem::Project(0), true);
    crate::app::test_support::answer_choices(&mut app, Ok(&[("ENG", "Engineering")]));
    crate::app::test_support::gh_lists(&mut app, "github.com", &["you", "you-work"]);
    for _ in 0..30 {
        let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
        if s.form.fields[s.form.focus].label == "Also reachable" {
            break;
        }
        app.on_key(crate::app::test_support::key(KeyCode::Tab));
    }
    let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
    assert_eq!(s.form.fields[s.form.focus].label, "Also reachable");
    assert_snapshot!(crate::app::test_support::draw_cursor(&mut app, 120, 40));
}

// ---- first run: a new project with Jira, signed in, to its Jira project ---------------------

/// A first run's app: no projects, and a keychain if `keychain`.
fn first_run(keychain: bool) -> crate::app::App {
    let mut app = offline(Saved::default());
    if keychain {
        app.keychain = Some(crate::keychain::macos_stub());
    }
    app
}

/// Types `text` over the value of the open form's field `label`.
fn type_into(app: &mut crate::app::App, label: &str, text: &str) {
    for _ in 0..20 {
        let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
        if s.form.fields[s.form.focus].label == label {
            app.on_key(crate::app::test_support::ctrl('u'));
            text.chars().for_each(|c| app.on_key(key(KeyCode::Char(c))));
            return;
        }
        app.on_key(key(KeyCode::Tab));
    }
    panic!("no field {label} shown");
}

/// `ctrl+a P`, a folder, Jira, its site and the new account's email.
fn new_jira_project(app: &mut crate::app::App) {
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('P')));
    // A folder that's there on every machine, so the project can be saved, and isn't a link to
    // another: the project is drawn where its path leads, and macOS's /tmp leads to /private/tmp.
    type_into(app, "Path", "/usr");
    type_into(app, "Tracker", "");
    app.on_key(key(KeyCode::Right));
    type_into(app, "Site", "acme.atlassian.net");
    type_into(app, "Email", "dana@example.com");
}

/// The projects a mock account sees, more than the list shows at once.
const PROJECTS: [(&str, &str); 7] = [
    ("DATA", "Data platform"),
    ("ENG", "Engineering"),
    ("MOB", "Mobile apps"),
    ("OPS", "Operations"),
    ("QA", "Quality"),
    ("SEC", "Security"),
    ("WEB", "Website"),
];

/// The home folder on the new project screens: more folders than the list shows at once.
const HOME: [&str; 9] =
    ["*acme", "*tools", "Desktop", "Documents", "Downloads", "Music", "Pictures", "src", ".config"];

/// The new project form as Path is typed: `typed` in the folder `dir`, which has `folders`.
fn typing_a_path(typed: &str, dir: &str, folders: &[&str]) -> crate::app::App {
    let mut app = first_run(true);
    new_project_form(&mut app);
    typed.chars().for_each(|c| app.on_key(key(KeyCode::Char(c))));
    answer_folders(&mut app, dir, Ok(folders));
    app
}

/// Nothing typed: the home folder's folders, repositories first.
#[test]
fn new_project_lists_the_home_folder() {
    let mut app = typing_a_path("", "~", &HOME);
    assert_snapshot!("new_project_at_80x24", draw(&mut app, 80, 24));
    assert_snapshot!("new_project_at_60x20", draw(&mut app, 60, 20));
}

/// A few letters narrow the list, and ↓ highlights a folder to fill in.
#[test]
fn new_project_narrowed_by_a_few_letters() {
    let mut app = typing_a_path("~/src/ac", "~/src", &["*acme", "*acme-web", "accounts", "web"]);
    app.on_key(key(KeyCode::Down));
    assert_snapshot!("new_project_narrowed_at_80x24", draw(&mut app, 80, 24));
    assert_snapshot!("new_project_narrowed_at_60x20", draw(&mut app, 60, 20));
}

/// Where the list doesn't fit under what's typed, the form scrolls to what Enter would take, in
/// this list and in the tracker's.
#[test]
fn a_small_screen_shows_the_highlighted_row() {
    let check = |app: &mut crate::app::App, label: &str, rows: usize| {
        for n in 0..rows {
            app.on_key(key(KeyCode::Down));
            let screen = draw(app, 60, 20);
            let Mode::Settings(s) = &app.mode else { panic!("Settings closed") };
            let list = &s.form.fields.iter().find(|f| f.label == label).unwrap().list;
            let row = list.lines[list.highlighted().expect("nothing highlighted")].trim_end();
            assert!(screen.contains(row), "{label}'s row {n}, {row:?}:\n{screen}");
        }
        draw(app, 60, 20)
    };
    let mut app = typing_a_path("", "~", &HOME);
    let last = check(&mut app, "Path", HOME.len() - 1);
    assert_snapshot!("new_project_last_folder_at_60x20", last);
    // Typing goes back to the field.
    app.on_key(key(KeyCode::Char('d')));
    assert!(draw(&mut app, 60, 20).contains("  d "));
    let mut app = first_run(true);
    new_jira_project(&mut app);
    type_into(&mut app, "Token", "ATATT-mock-token");
    app.on_key(key(KeyCode::Tab));
    crate::app::test_support::answer_choices(&mut app, Ok(&PROJECTS));
    let last = check(&mut app, "Project", PROJECTS.len());
    assert_snapshot!("first_run_3_last_project_at_60x20", last);
}

#[test]
fn new_project_with_nothing_matching() {
    let mut app = typing_a_path("~/src/xyz", "~/src", &["*acme", "web"]);
    assert_snapshot!("new_project_nothing_matching_at_80x24", draw(&mut app, 80, 24));
    assert_snapshot!("new_project_nothing_matching_at_60x20", draw(&mut app, 60, 20));
}

/// Jira picked: its site, then a new account's fields in the same form, the token to paste last.
#[test]
fn first_run_1_new_project_with_jira() {
    let mut app = first_run(true);
    new_jira_project(&mut app);
    assert_snapshot!(draw(&mut app, 120, 40));
}

/// At 80 columns the token page's URL wraps, whole, on lines of its own: never cut with `…`.
#[test]
fn first_run_1_at_80_columns() {
    let mut app = first_run(true);
    new_jira_project(&mut app);
    let screen = draw(&mut app, 80, 40);
    let lines: Vec<&str> = screen.lines().collect();
    let first = lines.iter().position(|l| l.contains("https://")).expect("no URL drawn");
    let url: String =
        lines[first..first + 2].iter().map(|l| l.rsplit('│').nth(1).unwrap().trim()).collect();
    assert_eq!(url, "https://id.atlassian.com/manage-profile/security/api-tokens");
    assert!(lines[first - 1].contains("Get a token:"), "{screen}");
    assert_snapshot!(screen);
}

/// The token pasted and Tab: taskman signs in and lists the Jira projects.
#[test]
fn first_run_2_listing_the_projects() {
    let mut app = first_run(true);
    new_jira_project(&mut app);
    type_into(&mut app, "Token", "ATATT-mock-token");
    app.on_key(key(KeyCode::Tab));
    assert_snapshot!(draw(&mut app, 120, 40));
}

/// Where there's no keychain (WSL, a server): the token goes in a file only the user can read.
#[test]
fn first_run_2_without_a_keychain() {
    let mut app = first_run(false);
    new_jira_project(&mut app);
    app.on_key(key(KeyCode::Tab));
    assert_snapshot!(draw(&mut app, 120, 40));
}

/// The projects listed: ↓ picks one; typing narrows them.
#[test]
fn first_run_3_projects_listed() {
    let mut app = first_run(true);
    new_jira_project(&mut app);
    type_into(&mut app, "Token", "ATATT-mock-token");
    app.on_key(key(KeyCode::Tab));
    crate::app::test_support::answer_choices(&mut app, Ok(&PROJECTS));
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Down));
    assert_snapshot!(draw(&mut app, 120, 40));
}

/// The list couldn't load: why, and the key can still be typed.
#[test]
fn first_run_3_projects_not_listed() {
    let mut app = first_run(true);
    new_jira_project(&mut app);
    type_into(&mut app, "Token", "ATATT-mock-token");
    app.on_key(key(KeyCode::Tab));
    let e = "Jira rejected the credentials (check the email and API token)";
    crate::app::test_support::answer_choices(&mut app, Err(e));
    assert_snapshot!(draw(&mut app, 120, 40));
}

/// A variable that isn't set: what to add where, and the keychain instead.
#[test]
fn first_run_4_a_variable_that_is_not_set() {
    let mut app = first_run(true);
    new_jira_project(&mut app);
    type_into(&mut app, "Keep in", "");
    app.on_key(key(KeyCode::Right));
    type_into(&mut app, "Project", "");
    // Listed: the sign-in is read when focus leaves it, and the account is checked on Enter.
    crate::app::test_support::answer_choices(&mut app, Ok(&PROJECTS));
    type_into(&mut app, "Project", "ENG");
    app.on_key(key(KeyCode::Enter));
    let e = "JIRA_API_TOKEN isn't set in the shell taskman started from: add export JIRA_API_TOKEN=… to ~/.zshrc, then open a new terminal and start taskman there";
    crate::app::test_support::answer_check(&mut app, Err(e.into()));
    assert_snapshot!(draw(&mut app, 120, 40));
}

/// A project picked and the connection works: the account and project are saved, and the Add form
/// opens on it.
#[test]
fn first_run_5_connected() {
    let mut app = first_run(true);
    new_jira_project(&mut app);
    type_into(&mut app, "Token", "ATATT-mock-token");
    app.on_key(key(KeyCode::Tab));
    crate::app::test_support::answer_choices(&mut app, Ok(&PROJECTS));
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Enter));
    crate::app::test_support::answer_check(&mut app, Ok(("Dana Reyes", "")));
    assert_eq!(app.config.accounts[0].token, "keychain:jira-1");
    assert_eq!(app.projects[0].tracker.as_ref().map(|t| t.key.as_str()), Some("ENG"));
    assert_snapshot!(draw(&mut app, 120, 40));
}

/// The first-run Jira form taller than the screen, as a user goes through it: Tab to Project,
/// type a key and Enter with no site. The form scrolls to Project, and its error and keys stay
/// at the bottom.
fn first_run_without_a_site(w: u16, h: u16) -> String {
    let mut app = first_run(true);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('P')));
    draw(&mut app, w, h);
    app.on_key(key(KeyCode::Tab));
    app.on_key(key(KeyCode::Right));
    for _ in 0..6 {
        app.on_key(key(KeyCode::Tab));
        draw(&mut app, w, h);
    }
    "xyz".chars().for_each(|c| app.on_key(key(KeyCode::Char(c))));
    app.on_key(key(KeyCode::Enter));
    crate::app::test_support::draw_cursor(&mut app, w, h)
}

#[test]
fn first_run_without_a_site_at_80x24() {
    let screen = first_run_without_a_site(80, 24);
    for want in ["Project  xyz", "Enter the Jira Cloud site", "Esc back to list"] {
        assert!(screen.contains(want), "{want:?} not shown:\n{screen}");
    }
    assert_snapshot!(screen);
}

/// At 60 columns each value and hint goes under its label: a hint keeps a line's width.
#[test]
fn first_run_without_a_site_at_60x20() {
    let screen = first_run_without_a_site(60, 20);
    for want in ["xyz", "Enter the Jira Cloud site", "Esc back to list"] {
        assert!(screen.contains(want), "{want:?} not shown:\n{screen}");
    }
    assert_snapshot!(screen);
}

/// Settings → General being edited, drawn at `w` by `h` on its last row: each row is drawn on the
/// way, as the form scrolls by what was last shown.
fn general_at_its_end(app: &mut crate::app::App, w: u16, h: u16) -> String {
    app.open_settings(SettingsItem::General, true);
    let crate::app::Mode::Settings(settings) = &app.mode else { unreachable!() };
    for _ in 1..settings.form.fields.len() {
        app.on_key(key(KeyCode::Down));
        draw(app, w, h);
    }
    draw(app, w, h)
}

/// Settings → General where the logins report usage limits: each CLI's limit is a percent of its
/// week, with where the week stands now, and no row takes dollars. A cap set earlier isn't in
/// use, and has a row only to say so and remove it.
#[test]
fn settings_general_limits_as_percents() {
    use crate::store::Cli;
    let mut app = spend_app(limits_app(&[Cli::Claude, Cli::Codex]), 215);
    Cli::Claude.set_limit(&mut app.config, Some(80));
    assert_snapshot!(general_at_its_end(&mut app, 100, 34));
    // With no cap set there's no such row.
    let mut app = limits_app(&[Cli::Claude, Cli::Codex]);
    assert!(!general_at_its_end(&mut app, 100, 34).contains("Monthly cap"));
}

/// Settings → General where Claude's login reports no limits and a response's cost was seen: its
/// limit is in dollars, and with none set that row is all there is. Codex's is a percent.
#[test]
fn settings_general_limit_in_dollars_unset() {
    let mut app = acme_app();
    app.cost_seen = true;
    assert_snapshot!(general_at_its_end(&mut app, 100, 34));
}

/// Settings → General with a limit of $500 a month set and $215 of it spent, as corrected: the
/// day it resets and what's spent show under it.
#[test]
fn settings_general_spending_cap() {
    let mut app = spend_app(acme_app(), 215);
    // Whatever day the test runs on, the form shows the same one.
    app.config.set_cap_day(1);
    let now = crate::util::now();
    let period = crate::spend::Period::at(now, 1).unwrap();
    app.spend.correct(&period, 215_000_000, now);
    assert_snapshot!(general_at_its_end(&mut app, 100, 34));
}

/// Settings → General at 80x24, on its last field: scrolled to it, with the fields above counted.
#[test]
fn settings_general_at_80x24() {
    let mut app = acme_app();
    assert_snapshot!(general_at_its_end(&mut app, 80, 24));
}

/// Settings → General at 60x20, on its first field.
#[test]
fn settings_general_at_60x20() {
    let mut app = acme_app();
    app.open_settings(SettingsItem::General, true);
    assert_snapshot!(draw(&mut app, 60, 20));
}

/// Deleting an account whose token is in the keychain offers to delete that too.
#[test]
fn delete_account_with_its_keychain_item() {
    let mut app = acme_app();
    app.keychain = Some(crate::keychain::macos_stub());
    let account = serde_json::json!({ "id": "jira-1", "provider": "jira", "email": "dana@example.com",
                                      "token": "keychain:jira-1" });
    app.config.accounts.push(serde_json::from_value(account).unwrap());
    app.mode = Mode::ConfirmDeleteAccount(1);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Project acme on GitHub Issues (acme/web, prefix ENG).
fn on_github(app: &mut crate::app::App) {
    let t = serde_json::json!({ "provider": "github", "site": "acme/web", "key": "ENG" });
    app.projects[0].tracker = Some(serde_json::from_value(t).unwrap());
}

/// A GitHub issue: its labels, assignees and the PRs that close it.
#[test]
fn github_issue_panel() {
    let mut app = acme_app();
    on_github(&mut app);
    app.prefs.show_gh = false;
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-52").unwrap();
    let issue = tv.jira.data.as_mut().unwrap();
    issue.summary = "Login fails with SSO".into();
    (issue.status, issue.status_category) = ("Open".into(), "new".into());
    (issue.issue_type, issue.priority) = ("bug, auth".into(), String::new());
    issue.assignee = "ana-example, ben-example".into();
    issue.prs = vec![
        crate::tracker::LinkedPr {
            number: 45,
            state: crate::github::PrState::Open,
            url: "https://github.com/acme/web/pull/45".into(),
        },
        crate::tracker::LinkedPr {
            number: 40,
            state: crate::github::PrState::Closed,
            url: "https://github.com/acme/web/pull/40".into(),
        },
    ];
    draw(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// The open issues, assigned to you first, under the Ticket field.
#[test]
fn add_form_listing_open_issues() {
    let mut app = acme_app();
    on_github(&mut app);
    let issue = |number, title: &str, mine| crate::tracker::Listed {
        key: format!("ENG-{number}"),
        title: title.into(),
        mine,
    };
    let list = vec![
        issue(9, "Crash on start", true),
        issue(15, "Fix the login form so that a long title is cut to fit the form's width", false),
        issue(14, "Fix the search page", false),
        issue(12, "Login fails with SSO", false),
        issue(3, "Docs: explain setup", false),
        issue(2, "Slow export", false),
    ];
    let listing = app.start_listing(0).unwrap();
    app.open_issues_listed(listing, Ok(list));
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('n')));
    // Opens on Type, as an Agent; the list is under the Ticket field.
    app.on_key(key(KeyCode::Left));
    for _ in 0..5 {
        app.on_key(key(KeyCode::Tab));
    }
    assert_snapshot!(draw(&mut app, 80, 30));
}

/// A Linear project's open issues, ↓ pressed past the fifth: the window scrolled to the
/// highlight, with how many more are above and below it.
#[test]
fn add_form_picking_an_open_issue() {
    let mut app = acme_app();
    let titles = ["Fix the login page", "Export to CSV", "Slow search", "Crash on start"];
    let list = (1..=9)
        .map(|n: usize| crate::tracker::Listed {
            key: format!("ENG-{}", 60 + n),
            title: titles[n % titles.len()].into(),
            mine: n == 1,
        })
        .collect();
    let listing = app.start_listing(0).unwrap();
    app.open_issues_listed(listing, Ok(list));
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(key(KeyCode::Char('n')));
    // Opens on Type, as an Agent; the list is under the Ticket field.
    app.on_key(key(KeyCode::Left));
    for _ in 0..5 {
        app.on_key(key(KeyCode::Tab));
    }
    for _ in 0..6 {
        app.on_key(key(KeyCode::Down));
    }
    assert_snapshot!(draw(&mut app, 80, 30));
}

/// The terminal can shrink between the tick that laid the screen out and the draw: the frame's
/// buffer is the new size, and the session's pane and its links are written into it directly, so
/// the frame is laid out again from its own size.
#[test]
fn a_frame_smaller_than_the_layout_does_not_panic() {
    use crate::app::test_support::lay_out;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    let mut app = acme_app();
    lay_out(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
    let claude = app.areas.claude;
    assert!(claude.right() <= 80 && claude.bottom() <= 24, "{claude:?}");
    // The session now fits its pane.
    let s = app.tickets.iter().find(|tv| tv.t.key == "ENG-52").unwrap().session.as_ref().unwrap();
    let size = crate::term::size(crate::session::lock(&s.parser).screen());
    assert_eq!(size, (claude.height, claude.width));
}

#[test]
fn find_box_narrowing_the_sidebar() {
    let mut app = acme_app();
    draw(&mut app, 120, 30);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    for c in "sign".chars() {
        app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char(c)));
    }
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Down));
    assert_snapshot!(draw(&mut app, 120, 30));
}

/// Opened, before anything is typed: what it finds in the box, its keys in the footer.
#[test]
fn find_box_opened() {
    let mut app = acme_app();
    draw(&mut app, 120, 30);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    let screen = draw(&mut app, 120, 30);
    assert!(screen.contains(" Esc close · Enter go to it · ↑/↓ choose"), "{screen}");
    assert_snapshot!(screen);
}

/// A message that comes while the box is open takes the footer from its keys, so an error isn't
/// cleared by the next key unseen.
#[test]
fn find_box_with_an_error_toast() {
    let mut app = acme_app();
    draw(&mut app, 120, 30);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    app.error("Couldn't write ~/.cache/taskman/ENG-52/history.txt: disk full");
    let screen = draw(&mut app, 120, 30);
    assert!(screen.contains("disk full") && !screen.contains("Esc close"), "{screen}");
    assert_snapshot!(screen);
}

#[test]
fn find_box_without_a_match() {
    let mut app = acme_app();
    draw(&mut app, 120, 30);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    for c in "zzz".chars() {
        app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char(c)));
    }
    assert_snapshot!(draw(&mut app, 120, 30));
}

/// With the sidebar folded the find box is a picker over the screen.
#[test]
fn find_picker_with_the_sidebar_folded() {
    let mut app = acme_app();
    draw(&mut app, 80, 24);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn find_picker_narrowed() {
    let mut app = acme_app();
    draw(&mut app, 80, 24);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    for c in "sign".chars() {
        app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char(c)));
    }
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Down));
    assert_snapshot!(draw(&mut app, 80, 24));
}

#[test]
fn find_picker_in_a_narrow_window() {
    let mut app = acme_app();
    draw(&mut app, 64, 24);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    assert_snapshot!(draw(&mut app, 64, 24));
}

/// A short window, as a split pane: the spare rows round the box go first, and the list keeps
/// room for a card between its "more" rows.
#[test]
fn find_picker_in_a_short_window() {
    let mut app = acme_app();
    draw(&mut app, 80, 14);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    for _ in 0..3 {
        app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Down));
    }
    assert_snapshot!(draw(&mut app, 80, 14));
}

/// Scrolled to the last of more cards than fit: the top row counts those above.
#[test]
fn find_picker_scrolled() {
    let mut app = long_sidebar(20);
    draw(&mut app, 80, 24);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    for _ in 0..app.tickets.len() {
        app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Down));
    }
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// As `find_picker_scrolled`, with no card needing you and ENG-61, above the view, working: the
/// top row shows the working spinner in place of the ●.
#[test]
fn find_picker_scrolled_past_a_working_card() {
    let mut app = long_sidebar(20);
    for tv in &mut app.tickets {
        let working = tv.t.key == "ENG-61";
        tv.status.state = if working { AgentState::Working } else { AgentState::Idle };
    }
    draw(&mut app, 80, 24);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('/')));
    for _ in 0..app.tickets.len() {
        app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Down));
    }
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// ENG-53 and notes-writer wait, the second for longer: mid-bucket ages, so they draw the same on
/// any day.
fn waiting_app() -> crate::app::App {
    let mut app = acme_app();
    for (key, secs, input) in [
        ("ENG-53", 270, Some("cargo test --all-features 2>&1 | tail -n 40")),
        ("notes-writer", 2 * 3600 + 600, None),
    ] {
        let tv = app.tickets.iter_mut().find(|tv| tv.t.key == key).unwrap();
        tv.status.waiting_since = Some(crate::util::now() - secs);
        tv.status.permission = input.is_some();
        tv.status.tool = input.map(|_| "Bash".into());
        tv.status.input = input.map(str::to_string);
        tv.status.message = "Claude has a question about the release notes".into();
    }
    app
}

#[test]
fn waiting_queue_oldest_first() {
    let mut app = waiting_app();
    draw(&mut app, 120, 30);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('w')));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Down));
    assert_snapshot!(draw(&mut app, 120, 30));
}

/// A ticket whose worktree couldn't be made, on its card and in the list, while another is shown.
#[test]
fn waiting_queue_with_a_worktree_that_failed() {
    let mut app = waiting_app();
    let tv = app.tickets.iter_mut().find(|tv| tv.t.key == "ENG-70").unwrap();
    (tv.t.cwd, tv.t.branch, tv.t.created_worktree) = (tv.t.repo.clone(), None, false);
    tv.t.pending_worktree = Some(crate::store::PendingWorktree {
        error: Some("/src/acme-ENG-70 already exists; move it".into()),
        ..Default::default()
    });
    draw(&mut app, 120, 34);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('w')));
    assert_snapshot!(draw(&mut app, 120, 34));
}

#[test]
fn waiting_queue_on_a_narrow_screen() {
    let mut app = waiting_app();
    draw(&mut app, 60, 24);
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(crossterm::event::KeyCode::Char('w')));
    assert_snapshot!(draw(&mut app, 60, 24));
}

/// A permission prompt, as Claude draws one.
const PROMPT: &str = "⏺ I'll run the tests to check the redirect fix.\n\n Bash command\n   \
     cargo test --all-features 2>&1 | tail -n 40\n   Run the tests\n\n Do you want to proceed?\n \
     ❯ 1. Yes\n   2. Yes, and don't ask again for cargo test commands in this project\n   \
     3. No, and tell Claude what to do differently (esc)\n";

/// `waiting_app` with the needs-you view open on `w` by `h`, ENG-53 shown (`prefix ↓`), its
/// session at its prompt; the selection stays on ENG-52. `armed`: the moment it takes no keys
/// has passed.
fn answering(w: u16, h: u16, armed: bool) -> crate::app::App {
    use crate::app::test_support::{attach, ctrl, key};
    let mut app = waiting_app();
    draw(&mut app, w, h);
    attach(&mut app, "ENG-53", PROMPT);
    attach(&mut app, "notes-writer", "Which release should this go in?");
    app.on_key(ctrl('a'));
    app.on_key(key(KeyCode::Char('W')));
    app.on_key(ctrl('a'));
    app.on_key(key(KeyCode::Down));
    if armed && let Mode::Answer(q) = &mut app.mode {
        q.arming.release();
    }
    app
}

#[test]
fn needs_you_view() {
    let mut app = answering(120, 30, true);
    assert_snapshot!(draw(&mut app, 120, 30));
}

/// Just shown, it takes no keys for a moment, and the footer says so.
#[test]
fn needs_you_view_while_it_arms() {
    let mut app = answering(120, 30, false);
    assert_snapshot!(draw(&mut app, 120, 30));
}

/// The folded sidebar cuts the list to its width; the pane keeps its size.
#[test]
fn needs_you_view_on_a_narrow_screen() {
    let mut app = answering(70, 24, true);
    assert_snapshot!(draw(&mut app, 70, 24));
}

/// The prefix pressed in the view lists the view's own commands.
#[test]
fn needs_you_view_after_the_prefix() {
    let mut app = answering(120, 30, true);
    app.on_key(crate::app::test_support::ctrl('a'));
    assert_snapshot!(draw(&mut app, 120, 30));
}

/// Every session answered, the view stays open and says so.
#[test]
fn needs_you_view_with_nothing_left() {
    let mut app = answering(120, 30, true);
    for tv in &mut app.tickets {
        tv.status.state = AgentState::Idle;
    }
    // `prefix Esc` does nothing but look at the sessions again, as a tick would.
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(KeyCode::Esc));
    assert_snapshot!(draw(&mut app, 120, 30));
}

/// Requests wait while the view is open: it never says nothing does, and says how to get to them.
#[test]
fn needs_you_view_with_requests_waiting() {
    let mut app = answering(120, 30, true);
    ask_to_add(&mut app, "tester");
    let screen = draw(&mut app, 120, 30);
    assert!(screen.lines().last().unwrap().contains("back, to a request"), "{screen}");
    ask_to_add(&mut app, "reviewer");
    for tv in &mut app.tickets {
        tv.status.state = AgentState::Idle;
    }
    app.on_key(crate::app::test_support::ctrl('a'));
    app.on_key(crate::app::test_support::key(KeyCode::Esc));
    let screen = draw(&mut app, 120, 30);
    assert!(!screen.contains("Nothing needs you"), "{screen}");
    assert_snapshot!(screen);
}

#[test]
fn sidebar_badge_with_the_waiting_age() {
    let mut app = waiting_app();
    assert_snapshot!(draw(&mut app, 120, 30));
}

#[test]
fn sidebar_badge_with_the_waiting_age_in_the_narrowest_sidebar() {
    let mut app = waiting_app();
    assert_snapshot!(draw(&mut app, 64, 24));
}

/// Short of room, the footer's count drops the finished turns, then its words, before going.
#[test]
fn footer_count_without_the_finished_turns_at_64_columns() {
    let mut app = acme_app();
    let screen = draw(&mut app, 64, 24);
    assert!(screen.lines().last().is_some_and(|l| l.ends_with("▲ 2 need you \"")), "{screen}");
    assert_snapshot!(screen);
}

#[test]
fn footer_count_whole_at_70_columns() {
    let mut app = acme_app();
    let screen = draw(&mut app, 70, 24);
    assert!(screen.contains("▲ 2 need you · ● 2 finished"), "{screen}");
    assert_snapshot!(screen);
}

#[test]
fn footer_count_in_short_at_52_columns() {
    let mut app = acme_app();
    let screen = draw(&mut app, 52, 24);
    assert!(
        screen.lines().last().is_some_and(|l| l.ends_with(" ▲ 2 \"") && !l.contains("need")),
        "{screen}"
    );
}

/// `app` with each of `clis` having read its account's usage limits: Claude's a minute ago,
/// Codex's two and a half hours ago, as a session idle since then leaves it.
fn limits_app(clis: &[crate::store::Cli]) -> crate::app::App {
    use crate::limits::{Reading, Window};
    use crate::store::Cli;
    let mut app = acme_app();
    let now = crate::util::now();
    for cli in clis {
        let (used, ago, resets_in) = match cli {
            Cli::Claude => (25.0, 60, 2 * 86400 + 4 * 3600 + 1800),
            Cli::Codex => (5.0, 9000, 6 * 86400 + 1800),
        };
        let week = Window { minutes: 10080, resets_at: Some(now + resets_in), used };
        let five = Window { minutes: 300, resets_at: Some(now + 3 * 3600 + 1800), used: 40.0 };
        let windows = if *cli == Cli::Claude { vec![five, week] } else { vec![week] };
        let reading =
            Reading { at: now - ago, cli: cli.label().into(), windows, ..Default::default() };
        app.limits.fold(&reading, now);
    }
    app
}

/// The footer's last row.
fn footer(screen: &str) -> &str {
    screen.lines().last().unwrap()
}

/// The account's usage limits sit left of the footer's count, named by their CLI, each window by
/// its length when there are two.
#[test]
fn footer_usage_limits_named_at_160_columns() {
    let mut app = limits_app(&[crate::store::Cli::Claude]);
    let screen = draw(&mut app, 160, 40);
    assert!(footer(&screen).contains(" help   "), "{screen}");
    assert!(footer(&screen).contains("   Claude: 5h 40%, week 25%   ▲ 2 need you"), "{screen}");
    assert_snapshot!(screen);
}

/// Near a limit, its reset shows.
#[test]
fn footer_usage_limits_say_the_reset_near_the_limit() {
    use crate::limits::{Reading, Window};
    let mut app = limits_app(&[]);
    let now = crate::util::now();
    let five = Window { minutes: 300, resets_at: Some(now + 3 * 3600 + 1800), used: 94.0 };
    let week = Window { minutes: 10080, resets_at: Some(now + 2 * 86400), used: 60.0 };
    let reading =
        Reading { at: now, cli: "Claude".into(), windows: vec![five, week], ..Default::default() };
    app.limits.fold(&reading, now);
    let screen = draw(&mut app, 160, 40);
    assert!(
        footer(&screen).contains("   Claude: 5h 94% (resets in 3h 30m), week 60%   ▲"),
        "{screen}"
    );
}

/// Each CLI's account has its own limits, and a reading says its age once it's old.
#[test]
fn footer_usage_limits_of_both_clis_at_160_columns() {
    let mut app = limits_app(&crate::store::Cli::ALL);
    let screen = draw(&mut app, 160, 40);
    assert!(
        footer(&screen).contains("   Claude: 5h 40%, week 25% · Codex: 5% (2h ago)   ▲"),
        "{screen}"
    );
    assert_snapshot!(screen);
}

/// `acme_app` with Claude's week at 83%, past the limit of 80% the user set for it.
fn at_the_limit_app() -> crate::app::App {
    use crate::limits::{Reading, Window};
    use crate::store::Cli;
    let mut app = acme_app();
    let now = crate::util::now();
    let resets_at = Some(now + 2 * 86400 + 4 * 3600 + 1800);
    let week = Window { minutes: 10080, resets_at, used: 83.0 };
    let reading =
        Reading { at: now - 60, cli: "Claude".into(), windows: vec![week], ..Default::default() };
    app.limits.fold(&reading, now);
    Cli::Claude.set_limit(&mut app.config, Some(80));
    app.limited = vec![(Cli::Claude, std::time::Instant::now())];
    app
}

/// A session stopped at its CLI's usage limit, selected: what it last showed is still there to
/// read, with why it stopped and how to carry on under it; the sidebar shows it asleep, and the
/// footer marks the week that reached the limit.
#[test]
fn session_stopped_at_the_usage_limit_at_160_columns() {
    let mut app = at_the_limit_app();
    draw(&mut app, 160, 40);
    attach_asleep(&mut app, "ENG-52", SESSION);
    let screen = draw(&mut app, 160, 40);
    assert!(
        footer(&screen).contains("   Claude: 83% (limit 80%, resets in 2d 4h)   ▲"),
        "{screen}"
    );
    let shown = [
        "● I'll start with the token table.",
        "Claude limit reached: 80% of the week",
        "ENG-52's session is stopped until Claude is under your limit again",
        "Enter starts it anyway · the limit is in Settings (ctrl+a ,), under General",
    ];
    for want in shown {
        assert!(screen.contains(want), "{want:?} not shown:\n{screen}");
    }
    assert_snapshot!(screen);
}

/// A ticket not started since taskman did, selected at its CLI's usage limit: nothing stopped it,
/// so the pane says it waits, and how to start it.
#[test]
fn session_waiting_at_the_usage_limit_at_160_columns() {
    let mut app = at_the_limit_app();
    let sel = app.sel;
    app.tickets[sel].status.state = AgentState::NotStarted;
    let screen = draw(&mut app, 160, 40);
    let shown = [
        "Claude limit reached: 80% of the week",
        "ENG-52's session waits until Claude is under your limit again.",
        "Press Enter to start it anyway.",
    ];
    for want in shown {
        assert!(screen.contains(want), "{want:?} not shown:\n{screen}");
    }
    assert_snapshot!(screen);
}

/// `app` with a cap of $500 a month on what Claude sessions cost and `dollars` of it spent, as a
/// session's record says: the reset two weeks off, so it draws the same on any day. A response's
/// cost was seen, so the cap is in use unless the login reports limits too.
fn spend_app(mut app: crate::app::App, dollars: u64) -> crate::app::App {
    let now = crate::util::now();
    app.cost_seen = true;
    app.config.set_claude_cap(Some(500_000_000));
    app.config.set_cap_day(crate::spend::day_away(now));
    let mut record = crate::spend::Ledger::default();
    let counter = crate::spend::key("41-7", "conversation");
    record.note(&counter, now - 60, 0);
    record.note(&counter, now - 60, dollars * 1_000_000);
    app.spend.fold(&record);
    app
}

/// A login that reports no usage limits, with a cap set: the month's spend as a share of it,
/// marked as an estimate, where the limits would be.
#[test]
fn footer_spend_against_a_cap_at_160_columns() {
    let mut app = spend_app(acme_app(), 215);
    let screen = draw(&mut app, 160, 40);
    assert!(footer(&screen).contains(" help   "), "{screen}");
    assert!(footer(&screen).contains("   Claude: ~43%   ▲ 2 need you"), "{screen}");
    assert_snapshot!(screen);
    // Beside Codex's limits, and what a Codex session's "no reading yet" is said beside.
    let mut app = spend_app(limits_app(&[crate::store::Cli::Codex]), 215);
    let screen = draw(&mut app, 160, 40);
    assert!(footer(&screen).contains("   Claude: ~43% · Codex: 5% (2h ago)   ▲"), "{screen}");
    let mut app = spend_app(acme_app(), 215);
    select(&mut app, "ENG-61");
    let screen = draw(&mut app, 160, 40);
    assert!(footer(&screen).contains("   Claude: ~43% · Codex: no reading yet   ▲"), "{screen}");
    // Near the cap, when it resets: two weeks off, give or take the clocks changing.
    let mut app = spend_app(acme_app(), 470);
    let screen = draw(&mut app, 160, 40);
    assert!(footer(&screen).contains("   Claude: ~94% (resets in 1"), "{screen}");
    // A tiny share is a whole percent too, as an estimate knows no better.
    let mut app = spend_app(acme_app(), 0);
    let screen = draw(&mut app, 160, 40);
    assert!(footer(&screen).contains("   Claude: ~0%   ▲"), "{screen}");
    // With no cap, nothing, whatever was spent.
    let mut app = spend_app(acme_app(), 215);
    app.config.set_claude_cap(None);
    let screen = draw(&mut app, 160, 40);
    assert!(!footer(&screen).contains("Claude"), "{screen}");
}

/// A login that reports limits shows those, with a cap set too; and nothing between a reset
/// and its next response, never the estimate.
#[test]
fn footer_usage_limits_show_rather_than_the_spend_against_a_cap() {
    let mut app = spend_app(limits_app(&[crate::store::Cli::Claude]), 215);
    let screen = draw(&mut app, 160, 40);
    assert!(footer(&screen).contains("   Claude: 5h 40%, week 25%   ▲ 2 need you"), "{screen}");
    let mut app = spend_app(crate::app::test_support::acme_app(), 215);
    let gone = crate::limits::Window { minutes: 10080, resets_at: Some(1), used: 98.0 };
    let reading = crate::limits::Reading {
        at: crate::util::now() - 8 * 86_400,
        cli: "Claude".into(),
        windows: vec![gone],
        ..Default::default()
    };
    app.limits.fold(&reading, crate::util::now());
    let screen = draw(&mut app, 160, 40);
    assert!(!footer(&screen).contains("Claude"), "{screen}");
}

/// With a Codex session selected and only Claude's number in, the line says Codex has none, so
/// Claude's isn't read as the session's; and the other way round.
#[test]
fn footer_usage_limits_say_the_selected_sessions_cli_has_no_reading() {
    use crate::store::Cli;
    let mut app = limits_app(&[Cli::Claude]);
    select(&mut app, "ENG-61");
    let screen = draw(&mut app, 160, 40);
    assert!(
        footer(&screen).contains("   Claude: 5h 40%, week 25% · Codex: no reading yet   ▲"),
        "{screen}"
    );
    assert_snapshot!(screen);
    // With a Claude session selected, none for Codex.
    select(&mut app, "ENG-52");
    let screen = draw(&mut app, 160, 40);
    assert!(footer(&screen).contains("   Claude: 5h 40%, week 25%   ▲"), "{screen}");
    let mut app = limits_app(&[Cli::Codex]);
    let screen = draw(&mut app, 160, 40);
    assert!(
        footer(&screen).contains("   Claude: no reading yet · Codex: 5% (2h ago)   ▲"),
        "{screen}"
    );
}

/// Short of room for every CLI, the selected session's alone; shorter still, the count alone.
#[test]
fn footer_usage_limits_of_the_selected_session_alone_at_100_columns() {
    use crate::store::Cli;
    let mut app = limits_app(&Cli::ALL);
    select(&mut app, "ENG-61");
    let screen = draw(&mut app, 100, 24);
    assert!(footer(&screen).contains("   Codex: 5% (2h ago)   ▲ 2 need you"), "{screen}");
    assert!(!footer(&screen).contains("Claude"), "{screen}");
    assert_snapshot!(screen);
    select(&mut app, "ENG-52");
    let screen = draw(&mut app, 100, 24);
    assert!(footer(&screen).contains("   Claude: 5h 40%, week 25%   ▲ 2 need you"), "{screen}");
    let narrow = draw(&mut app, 80, 24);
    assert!(!footer(&narrow).contains('%'), "{narrow}");
    assert!(footer(&narrow).contains("▲ 2 need you · ● 2 finished"), "{narrow}");
}

/// With no session waiting there's no count, and the limits end the row.
#[test]
fn footer_usage_limits_end_the_row_with_no_count() {
    use crate::limits::{Reading, Window};
    let mut app = offline(crate::app::test_support::acme());
    let now = crate::util::now();
    let week = Window { minutes: 10080, resets_at: Some(now + 2 * 86400 + 1800), used: 25.0 };
    let reading =
        Reading { at: now, cli: "Claude".into(), windows: vec![week], ..Default::default() };
    app.limits.fold(&reading, now);
    let screen = draw(&mut app, 100, 24);
    assert!(footer(&screen).ends_with("   Claude: 25% \""), "{screen}");
}

/// An error toast is red and keeps the waiting count beside it.
#[test]
fn error_toast_with_the_waiting_count() {
    let mut app = acme_app();
    app.error("Couldn't write ~/.cache/taskman/ENG-52/history.txt: disk full");
    let screen = draw(&mut app, 80, 24);
    assert!(screen.contains("▲ 2 need you · ● 2 finished"), "{screen}");
    assert_snapshot!(screen);
}

/// A long error wraps onto the blank row above the footer, and the count stays on the last row.
#[test]
fn long_error_toast_wraps_above_the_footer() {
    let mut app = acme_app();
    app.error(LONG_ERROR);
    let screen = draw(&mut app, 80, 40);
    assert!(screen.contains("▲ 2 need you · ● 2 finished"), "{screen}");
    assert_snapshot!(screen);
}

/// Where there is no blank row to wrap onto, the message is cut and says where to read it whole.
#[test]
fn long_error_toast_on_a_short_screen_points_to_the_list() {
    let mut app = acme_app();
    app.error(LONG_ERROR);
    let screen = draw(&mut app, 80, 24);
    assert!(screen.contains(" ~ lists it"), "{screen}");
    assert_snapshot!(screen);
}

const LONG_ERROR: &str = "Couldn't create ENG-70's worktree: fatal: a branch named \
    'eng-70-fix-login' already exists, and git refused to check it out in /src/acme-ENG-70 \
    because another worktree has it checked out";

/// The notices: every toast shown (`ctrl+a ~`), newest first, errors red.
#[test]
fn notices_list() {
    let mut app = acme_app();
    app.toast("Marked as read");
    app.warn("No PR found for this ticket yet");
    app.error(LONG_ERROR);
    app.mode = Mode::Log(Default::default());
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Too many to show on a narrow screen: the keys wrap between hints, and the list gives up rows
/// to them rather than run under the border.
#[test]
fn notices_scrolling_on_a_narrow_screen() {
    let mut app = acme_app();
    for n in 1..=12 {
        app.toast(format!("Refreshed ENG-{n}"));
    }
    app.mode = Mode::Log(Default::default());
    let screen = draw(&mut app, 40, 16);
    assert!(screen.contains("other keys close"), "{screen}");
    assert_snapshot!(screen);
}

/// The acme app with the turns overlay open on ENG-52's log: a Claude-style turn, a Codex-style
/// one and one with no message, with what a terminal would act on in one of them.
fn turns_open() -> crate::app::App {
    use crate::app::test_support::{ctrl, key, settle_until};
    use crate::events_log::{self, Turn};
    use crossterm::event::KeyCode;
    let mut app = acme_app();
    draw(&mut app, 100, 30);
    let log = events_log::log_path(&crate::store::status_file("/src/acme".as_ref(), "ENG-52"));
    let now = crate::util::now();
    let turns = [
        Turn::new(
            "Looked into the flaky login test: it races the session's start. Nothing changed yet.",
            vec![],
            vec![],
            now - 3 * 3600 - 1800,
        ),
        Turn::new(
            "**Summary**\n\n- Fixed the lint failure in `src/store.rs`: the \x1b]52;c;ZXZpbA==\x07\
             check now passes locally, and the *session store* keeps its order when two \
             sessions save at once.\n- Pushed the branch; CI is running.\n\n```sh\ncargo \
             clippy --all-targets -- -D warnings\n```\n\n## Next\n\n1. Wait for **CI**.",
            vec!["src/store.rs".into(), "src/main.rs".into(), "tests/store.rs".into()],
            vec!["0123456789abcdef".into(), "fedcba9876543210".into()],
            now - 330,
        ),
        Turn::new("", vec!["README.md".into()], vec!["abcdef0123456789".into()], now - 10),
    ];
    for t in &turns {
        events_log::append(&log, t).unwrap();
    }
    app.on_key(ctrl('a'));
    app.on_key(key(KeyCode::Char('d')));
    settle_until(&mut app, |a| matches!(&a.mode, Mode::Turns(t) if t.turns.is_some()));
    app
}

/// A session's turns (`ctrl+a d`), newest first, a row each: how long ago, files and commits,
/// and the first sentence of the CLI's last message, its Markdown taken out.
#[test]
fn turns_of_a_session() {
    let mut app = turns_open();
    let screen = draw(&mut app, 100, 30);
    assert!(screen.contains("Fixed the lint failure in src/store.rs: the"), "{screen}");
    assert_snapshot!(screen);
}

/// The turns of a session an agent talks to, its messages mixed in where they were written: `←`
/// what reached it, `→` what it sent, and no more than that. A turn its branch reached origin in
/// says so.
#[test]
fn turns_and_messages_of_a_session() {
    use crate::app::test_support::{ctrl, key, settle_until};
    use crate::events_log::{self, Direction, Message, Turn};
    use crossterm::event::KeyCode;
    let mut app = acme_app();
    draw(&mut app, 100, 30);
    let log = events_log::log_path(&crate::store::status_file("/src/acme".as_ref(), "ENG-52"));
    let now = crate::util::now();
    let peer = |name: &str| Some(name.to_string());
    let got = |text: &str, during, ts| Message {
        dir: Direction::In,
        peer: peer("lead"),
        text: text.into(),
        during,
        ts,
        ..Message::default()
    };
    let turn = |text: &str, files: Vec<String>, commit: &str, on_origin, ts| Turn {
        on_origin,
        ..Turn::new(text, files, vec![commit.to_string()], ts)
    };
    let write = |m: &Message| events_log::append_message(&log, m).unwrap();
    write(&got("Look into the flaky login test.", false, now - 3 * 3600 - 1800));
    write(&got("Also check the macOS job.", true, now - 2 * 3600 - 1800));
    events_log::append(
        &log,
        &Turn::new("Looked into the flaky login test: it races.", vec![], vec![], now - 2 * 3600),
    )
    .unwrap();
    write(&got("Fix the lint failure.", false, now - 750));
    // An address it never heard from: "a session", never the address.
    write(&Message { text: "Is the API stable?".into(), ts: now - 690, ..Message::default() });
    let files = vec!["src/parser.rs".into(), "src/main.rs".into(), "tests/parser.rs".into()];
    events_log::append(
        &log,
        &turn("Fixed the lint failure in the parser.", files, "a1b2c3d4", true, now - 570),
    )
    .unwrap();
    write(&Message {
        peer: peer("lead"),
        text: "Fixed; CI is running.\x1b]52;c;ZXZpbA==\x07".into(),
        ts: now - 510,
        ..Message::default()
    });
    app.on_key(ctrl('a'));
    app.on_key(key(KeyCode::Char('d')));
    settle_until(&mut app, |a| matches!(&a.mode, Mode::Turns(t) if t.turns.is_some()));
    let screen = draw(&mut app, 100, 30);
    assert!(screen.contains("← lead") && screen.contains("→ lead"), "{screen}");
    assert!(screen.contains("→ a session") && screen.contains("during a turn"), "{screen}");
    assert!(screen.contains("on origin") && !screen.contains("uds:"), "{screen}");
    assert!(!screen.contains("pushed"), "{screen}");
    assert!(!screen.contains('\x1b'), "{screen}");
    assert_snapshot!(screen);
}

/// A Codex session's list: what its hooks can see, which is turns and git's word on origin, and the
/// messages `taskman send` carried.
#[test]
fn turns_of_a_codex_session() {
    use crate::app::test_support::{ctrl, key, settle_until};
    use crate::events_log::{self, Direction, Message, Turn};
    use crossterm::event::KeyCode;
    let mut app = acme_app();
    select(&mut app, "ENG-61");
    draw(&mut app, 100, 30);
    let log = events_log::log_path(&crate::store::status_file("/src/acme".as_ref(), "ENG-61"));
    let now = crate::util::now();
    let mut reached = Turn::new(
        "Pushed the export limit.",
        vec!["src/a.rs".into()],
        vec!["a1b2c3d".into()],
        now - 330,
    );
    reached.on_origin = true;
    events_log::append(&log, &Turn::new("Read the export code.", vec![], vec![], now - 1800))
        .unwrap();
    events_log::append(&log, &reached).unwrap();
    let carry = |dir, peer, text, ago| {
        events_log::append_message(&log, &Message::carried(dir, peer, text, now - ago)).unwrap();
    };
    carry(Direction::In, Some("one"), "Is the API stable?\nIt broke once.", 270);
    carry(Direction::Out, Some("one"), "Yes, since Monday.\x1b]52;c;ZXZpbA==\x07", 210);
    carry(Direction::In, None, "Rebase, please.", 150);
    // Text that merely looks like a message, as a prompt quoting the wrapper could leave.
    let looks_like = events_log::Message {
        dir: events_log::Direction::In,
        peer: Some("lead".into()),
        text: "Fix the lint failure.".into(),
        ts: now - 60,
        ..events_log::Message::default()
    };
    events_log::append_message(&log, &looks_like).unwrap();
    app.on_key(ctrl('a'));
    app.on_key(key(KeyCode::Char('d')));
    settle_until(&mut app, |a| matches!(&a.mode, Mode::Turns(t) if t.turns.is_some()));
    let screen = draw(&mut app, 100, 30);
    assert!(screen.contains("on origin") && screen.contains("← a command"), "{screen}");
    assert!(screen.contains("← one") && screen.contains("→ one"), "{screen}");
    assert!(!screen.contains('\x1b') && !screen.contains("It broke"), "{screen}");
    assert!(!screen.contains("← lead") && !screen.contains("Fix the lint"), "{screen}");
    assert_snapshot!(screen);
}

/// Enter opens the selected turn under its row: its whole message, its Markdown taken out, list
/// items wrapped under their text.
#[test]
fn a_turn_opened() {
    use crate::app::test_support::key;
    use crossterm::event::KeyCode;
    let mut app = turns_open();
    app.on_key(key(KeyCode::Down));
    app.on_key(key(KeyCode::Enter));
    let screen = draw(&mut app, 100, 30);
    assert!(!screen.contains("**") && !screen.contains('`'), "{screen}");
    assert_snapshot!(screen);
}

/// A sandboxed ticket whose clone failed: said as the clone, with no main checkout offered.
#[test]
fn a_sandboxed_clone_that_failed() {
    let mut app = acme_app();
    crate::app::test_support::sandbox_all(&mut app, 0);
    select(&mut app, "ENG-53");
    let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-53").unwrap();
    let pending = app.tickets[i].t.pending_worktree.get_or_insert_default();
    pending.error = Some("git init failed: no space left on device".into());
    assert_snapshot!(draw(&mut app, 100, 24));
}

/// A sandboxed ticket whose branch wasn't fetched at its last turn's end: its pane's header says
/// so until a fetch brings it in.
#[test]
fn a_branch_not_fetched() {
    let mut app = acme_app();
    draw(&mut app, 100, 24);
    attach(&mut app, "ENG-52", SESSION);
    let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-52").unwrap();
    let gone = "its clone at /work/clones/ENG-52 is gone".to_string();
    app.tickets[i].fetch_note = Some((crate::app::Fetch::NotFetched, gone));
    assert_snapshot!(draw(&mut app, 100, 24));
}

// ---- the Tiles layout (`app::tiles`) -----------------------------------------------------------

/// `acme_app` in the Tiles layout, laid out at `w` by `h`, on every project.
fn tiled(w: u16, h: u16) -> crate::app::App {
    let mut app = acme_app();
    app.set_layout(crate::store::Layout::Tiles);
    draw(&mut app, w, h);
    app
}

/// Every project as a tile: its sessions' counts, its PRs in short, and the one that most wants
/// you, the cursor on acme.
#[test]
fn tiles_every_project() {
    let mut app = tiled(160, 40);
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// At 80 by 24 the tiles go two to a row.
#[test]
fn tiles_every_project_small() {
    let mut app = tiled(80, 24);
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// Narrower than two tiles, one to a row, their text cut to fit.
#[test]
fn tiles_every_project_narrow() {
    let mut app = tiled(36, 16);
    assert_snapshot!(draw(&mut app, 36, 16));
}

/// acme's agents and tickets as cards, the cursor on the selected session's, ENG-52.
#[test]
fn tiles_one_project() {
    let mut app = tiled(160, 40);
    app.on_key(key(KeyCode::Enter));
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// At 80 by 24 the cards go two to a row, wider than at 160 by 40, where they go four.
#[test]
fn tiles_one_project_small() {
    let mut app = tiled(80, 24);
    app.on_key(key(KeyCode::Enter));
    assert_snapshot!(draw(&mut app, 80, 24));
}

/// ENG-52's session at the full width, its panels beside it, under where it is.
#[test]
fn tiles_session() {
    let mut app = tiled(160, 40);
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    draw(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    assert_snapshot!(draw(&mut app, 160, 40));
}

/// Help on the tiles says what keys and clicks do there, under its opening line and the mouse's.
#[test]
fn help_on_the_tiles() {
    let mut app = tiled(120, 64);
    app.mode = Mode::Help(Default::default());
    let screen = draw(&mut app, 120, 64);
    assert!(screen.contains("On the tiles: the arrows move"), "{screen}");
    assert!(screen.contains("second click (or Enter) opens it"), "{screen}");
    assert_snapshot!(screen);
}

/// A sandboxed ticket's session in the tiles has the same header as in the sidebar's layout,
/// its notes on its last fetch included.
#[test]
fn tiles_session_says_its_branch_wasnt_fetched() {
    let mut app = tiled(160, 40);
    app.on_key(key(KeyCode::Enter));
    app.on_key(key(KeyCode::Enter));
    draw(&mut app, 160, 40);
    attach(&mut app, "ENG-52", SESSION);
    let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-52").unwrap();
    use crate::app::Fetch;
    for (fetch, badge) in [
        (Fetch::NotFetched, " not fetched"),
        (Fetch::Kept, " branch kept"),
        (Fetch::Dropped, " commits dropped"),
        (Fetch::OffBranch, " off its branch"),
    ] {
        app.tickets[i].fetch_note = Some((fetch, "its clone is on feature/x".into()));
        let screen = draw(&mut app, 160, 40);
        let header = screen.lines().find(|l| l.contains("All projects")).unwrap();
        assert!(header.contains(badge), "{screen}");
    }
}

/// The first click on a card only points at it, and the footer says how to open it.
#[test]
fn tiles_a_card_pointed_at() {
    let mut app = tiled(160, 40);
    app.on_key(key(KeyCode::Enter));
    draw(&mut app, 160, 40);
    let (r, _) =
        *app.tiles.hits.iter().find(|(_, h)| matches!(h, crate::app::Hit::Ticket(_))).unwrap();
    app.on_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: r.x + 2,
        row: r.y + 1,
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    assert_snapshot!(draw(&mut app, 160, 40));
}
