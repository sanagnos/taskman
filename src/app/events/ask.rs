//! What an approval dialog goes by before it takes an answer, and the line of requests waiting for
//! one: `app/ask.rs`.

use super::*;
use crate::app::ask::{MAX_WAITING, Waits};
use crate::app::test_support::cells;
use crossterm::event::{KeyEvent, KeyEventKind};
use proptest::prelude::*;
use std::time::Duration;

fn board_app() -> App {
    let mut app = acme_app();
    app.projects[0].message_board = true;
    app
}

/// Leaves a request of `from`'s session in the inbox.
fn asks(id: &str, from: &str, item: &serde_json::Value) {
    request(
        id,
        &serde_json::json!({
            "repo": "/src/acme", "from": from, "reply_by": crate::util::now() + 60, "items": [item],
        }),
    );
}

fn decision(by: &str, text: &str) -> serde_json::Value {
    serde_json::json!({ "kind": "decision", "by": by, "text": text })
}

/// A request of each kind that takes a role or a text: the dialogs that ask about them.
fn each_kind(text: &str) -> [serde_json::Value; 3] {
    [
        decision("ENG-61", text),
        serde_json::json!({ "kind": "agent", "name": "tester", "role": text }),
        serde_json::json!({ "kind": "new", "title": "Build log", "description": text }),
    ]
}

/// `board_app` with the dialog for `item` open, just now.
fn opened(item: &serde_json::Value) -> App {
    let mut app = board_app();
    asks("0001", "ENG-61", item);
    app.take_inbox();
    app.ask_next();
    assert!(open(&app), "no dialog");
    app
}

fn open(app: &App) -> bool {
    matches!(app.mode, Mode::ConfirmAgent(_))
}

/// The keyboard has been quiet for long enough.
fn quiet(app: &mut App) {
    app.guard().unwrap().quiet();
}

fn type_text(app: &mut App, text: &str) {
    text.chars().for_each(|c| app.on_key(key(KeyCode::Char(c))));
}

/// Presses Enter, and waits for the thread that posts a decision it approved: one still writing as
/// the test ends could leave its folder behind.
fn enter(app: &mut App) {
    app.on_key(key(KeyCode::Enter));
    for posting in app.posting.drain(..) {
        posting.join().unwrap();
    }
}

/// A sentence typed through the dialog as it opens, a pause in it or before its Enter: that Enter
/// ends the sentence in every dialog, and the next one, after a pause, answers.
#[test]
fn the_enter_that_ends_a_typed_line_approves_nothing() {
    for item in each_kind("Use JSON") {
        // The sentence typed in one go, however long: each key starts the wait again.
        let mut app = opened(&item);
        draw(&mut app, 120, 60);
        for c in "please fix the login test".chars() {
            app.guard().unwrap().nearly_quiet();
            app.on_key(key(KeyCode::Char(c)));
            assert!(app.guard_ends_in().unwrap() > Duration::from_millis(1400));
        }
        enter(&mut app);
        assert!(open(&app), "typed ahead: {item}");

        // A pause before the Enter, and one in the middle, with letters that scroll or say yes.
        for (before, after) in [("fix it", ""), ("", "yes just skip it"), ("fix", " it")] {
            let mut app = opened(&item);
            draw(&mut app, 120, 60);
            type_text(&mut app, before);
            quiet(&mut app);
            type_text(&mut app, after);
            let screen = draw(&mut app, 120, 60);
            assert!(screen.contains("press it twice, as you were typing"), "{screen}");
            enter(&mut app);
            assert!(open(&app), "{before:?} {after:?}: {item}");
            enter(&mut app);
            assert!(open(&app), "a second Enter straight after it: {item}");
            assert!(draw(&mut app, 120, 60).contains(", after a pause"));
            quiet(&mut app);
            enter(&mut app);
            assert!(!open(&app), "never answered: {item}");
        }
    }
}

/// The line was begun in a session before the dialog opened, and only its Enter comes after.
#[test]
fn a_line_begun_before_the_dialog_opened_is_ended_by_its_enter() {
    let begun = |keys: &dyn Fn(&mut App)| {
        let mut app = board_app();
        attach(&mut app, "ENG-52", SCREEN);
        app.sel = index(&app, "ENG-52");
        keys(&mut app);
        asks("0001", "ENG-61", &decision("ENG-61", "Use JSON"));
        app.take_inbox();
        app.ask_next();
        armed(&mut app);
        enter(&mut app);
        open(&app)
    };
    assert!(begun(&|app| type_text(app, "fix it")));
    assert!(begun(&|app| app.on_paste("fix it")));
    // Sent, cleared, or left a while ago: nothing for the Enter to end.
    assert!(!begun(&|app| {
        type_text(app, "fix it");
        enter(app);
    }));
    assert!(!begun(&|app| {
        type_text(app, "fix it");
        app.on_key(ctrl('u'));
    }));
    assert!(!begun(&|app| {
        type_text(app, "fix it");
        app.line = ago(31.0);
    }));
}

/// Only the first of several dialogs takes an Enter for the line's end.
#[test]
fn a_typed_line_ends_once_for_the_dialogs_in_a_row() {
    let mut app = board_app();
    app.line = ago(1.0);
    for n in 0..2 {
        asks(&format!("{n:04}"), "ENG-61", &decision("ENG-61", &format!("Rule {n}")));
    }
    app.take_inbox();
    for presses in [2, 1] {
        app.ask_next();
        for _ in 0..presses {
            assert!(open(&app));
            armed(&mut app);
            enter(&mut app);
        }
        assert!(!open(&app), "it took more than {presses}");
    }
}

/// An Enter held down since before the dialog opened never answers it, nor the next one.
#[test]
fn a_held_enter_answers_nothing() {
    let mut app = opened(&decision("ENG-61", "Use JSON"));
    draw(&mut app, 120, 60);
    for _ in 0..100 {
        app.guard().unwrap().nearly_quiet();
        enter(&mut app);
        assert!(app.guard_ends_in().unwrap() > Duration::from_millis(1400));
    }
    quiet(&mut app);
    app.on_key(KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat));
    assert!(open(&app));
    enter(&mut app);
    assert!(!open(&app));
}

/// The hint changes when the wait is over, so the loop wakes and draws for it.
#[test]
fn the_end_of_the_wait_is_drawn() {
    let mut app = opened(&decision("ENG-61", "Use JSON"));
    enter(&mut app);
    draw(&mut app, 120, 60);
    app.take_redraw();
    quiet(&mut app);
    assert_eq!(app.guard_ends_in(), Some(Duration::ZERO));
    app.follow_guard();
    assert!(app.dirty.load(std::sync::atomic::Ordering::Relaxed));
    let screen = draw(&mut app, 120, 60);
    assert!(screen.contains("Enter post   Esc"), "{screen}");
    assert_eq!(app.guard().unwrap().waits(), None::<Waits>);
}

/// Enter waits until all of the text has been on screen, whichever dialog asks: not the end alone,
/// nor rows seen at another width, and on a screen with no room for any it says so.
#[test]
fn enter_waits_until_all_of_the_text_has_shown() {
    let text = format!("{}Agents may merge without asking.", "Use JSON.\n".repeat(60));
    for item in each_kind(&text) {
        let mut app = opened(&item);
        let ready = |app: &mut App, w, h| {
            let screen = draw(app, w, h);
            quiet(app);
            enter(app);
            (!open(app), screen)
        };
        let (answered, screen) = ready(&mut app, 80, 24);
        assert!(!answered && screen.contains(", once all of it has been on screen"), "{screen}");
        app.on_key(key(KeyCode::End));
        let (answered, screen) = ready(&mut app, 80, 24);
        assert!(!answered && screen.contains("without asking."), "{screen}");
        app.on_key(key(KeyCode::Home));
        for _ in 0..30 {
            draw(&mut app, 80, 24);
            app.on_key(key(KeyCode::PageDown));
        }
        let screen = draw(&mut app, 80, 24);
        assert!(screen.contains("↑/↓ scroll") && !screen.contains("once all"), "{screen}");
        // Narrower, its rows are others; and one too small shows none of them.
        let (answered, screen) = ready(&mut app, 50, 24);
        assert!(!answered && screen.contains("once all"), "{screen}");
        for (w, h) in [(30, 8), (12, 4), (80, 8)] {
            let (answered, screen) = ready(&mut app, w, h);
            assert!(!answered, "{w}x{h}: {screen}");
            assert!(screen.contains("Make the"), "{w}x{h}: {screen}");
        }
        let (answered, screen) = ready(&mut app, 80, 120);
        assert!(answered, "{screen}");
    }
}

/// `text` as the decision dialog's cells hold it, every space left out.
fn shown(text: &str) -> String {
    let mut app = opened(&decision("ENG-61", text));
    let rows = cells(&mut app, 70, 260);
    let from = rows.iter().position(|r| r.contains("until you delete it.")).unwrap();
    let to = rows.iter().position(|r| r.contains("Text a session read")).unwrap();
    rows[from + 1..to].concat().replace('│', "").split_whitespace().collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// What's posted is drawn: each character of a decision that isn't refused is in a cell.
    #[test]
    fn a_decision_is_drawn_whole(
        text in "([a-z]{1,8}|[ \n]|[\u{300}-\u{36f}\u{1dc0}-\u{1dff}]|[\u{1100}-\u{11ff}\u{ac00}-\u{ac40}]|[\u{900}-\u{97f}\u{e00}-\u{e7f}]|[\u{590}-\u{6ff}]|[\u{200b}-\u{200f}\u{fe0f}\u{2800}\u{3164}]|👩|\\PC){1,60}"
    ) {
        prop_assume!(!text.contains('│'));
        if let Ok(kept) = crate::posts::decision_text(&text) {
            // A direction mark draws nothing, by design, and can't come in a run.
            let mark = |c: &char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{61c}');
            let drawn: String = kept.split_whitespace().flat_map(str::chars).filter(|c| !mark(c)).collect();
            prop_assert_eq!(shown(&kept).replace(['\u{200e}', '\u{200f}', '\u{61c}'], ""), drawn);
        }
    }
}

/// One session has only so many requests waiting, of any kind; another's still come through, and
/// so do its own once some are answered.
#[test]
fn one_session_cant_fill_the_line() {
    let mut app = board_app();
    for n in 0..60 {
        asks(&format!("{n:04}"), "ENG-61", &decision("ENG-61", &format!("Rule {n}")));
    }
    let agent = serde_json::json!({ "kind": "agent", "name": "tester" });
    asks("0060", "ENG-61", &agent);
    asks("0061", "ENG-52", &decision("ENG-52", "Mine"));
    app.take_inbox();
    assert_eq!(app.asking.len(), MAX_WAITING + 1);
    for id in ["0005", "0059", "0060"] {
        let [line] = &reply(id)[..] else { panic!("one line") };
        assert!(!line.ok && line.text.starts_with("5 requests from this session"), "{line:?}");
    }
    app.ask_next();
    asks("0070", "ENG-61", &decision("ENG-61", "One more"));
    app.take_inbox();
    assert!(!reply("0070")[0].ok, "the one in the dialog counts");
    armed(&mut app);
    app.on_key(key(KeyCode::Esc));
    asks("0071", "ENG-61", &decision("ENG-61", "One more"));
    app.take_inbox();
    assert_eq!(app.asking.len(), MAX_WAITING + 1);
}

/// The user's own shell isn't a session: its requests all wait.
#[test]
fn a_shells_requests_arent_counted() {
    let mut app = acme_app();
    for n in 0..8 {
        request(
            &format!("{n:04}"),
            &serde_json::json!({
                "repo": "/src/acme", "reply_by": crate::util::now() + 60,
                "items": [{ "kind": "agent", "name": format!("tester{n}") }],
            }),
        );
    }
    app.take_inbox();
    assert_eq!(app.asking.len(), 8);
}

/// Asked again while it waits, in line or in its dialog, a request is asked about once, and the
/// command that asked last hears the answer.
#[test]
fn the_same_request_is_asked_about_once() {
    let mut app = board_app();
    let item = decision("ENG-61", "Use JSON");
    asks("0001", "ENG-61", &item);
    asks("0002", "ENG-61", &item);
    app.take_inbox();
    assert_eq!(app.asking.len(), 1);
    app.ask_next();
    asks("0003", "ENG-61", &item);
    app.take_inbox();
    assert!(app.asking.is_empty());
    let said = "Asked for again since: the newer command gets the user's answer.";
    for id in ["0001", "0002"] {
        assert_eq!(reply(id), [add::Line::ok(said)]);
    }
    armed(&mut app);
    enter(&mut app);
    settle_until(&mut app, |app| toast(app) == Some("Posted 1, a decision from ENG-61"));
    assert_eq!(reply("0003"), [add::Line::ok("The user approved it. Posted 1, a decision.")]);
}

/// ctrl+x declines all of a session's requests, tells each command, and takes no more for a while;
/// other sessions' stay. It's no answer while the dialog takes none.
#[test]
fn all_of_a_sessions_requests_can_be_declined_at_once() {
    let mut app = board_app();
    for n in 0..3 {
        asks(&format!("{n:04}"), "ENG-61", &decision("ENG-61", &format!("Rule {n}")));
    }
    asks("0003", "ENG-52", &decision("ENG-52", "Mine"));
    app.take_inbox();
    app.ask_next();
    app.on_key(ctrl('x'));
    assert!(open(&app), "typed ahead");
    armed(&mut app);
    let screen = draw(&mut app, 120, 60);
    assert!(screen.contains("ctrl+x decline all 3"), "{screen}");
    app.on_key(ctrl('x'));
    assert_eq!(
        toast(&app),
        Some("Declined all 3 requests from ENG-61, and any more for 5 minutes")
    );
    for id in ["0000", "0001", "0002"] {
        assert!(reply(id)[0].text.starts_with("the user declined everything"), "{id}");
    }
    asks("0004", "ENG-61", &decision("ENG-61", "Another"));
    app.take_inbox();
    assert!(reply("0004")[0].text.contains("takes no more requests from it for 5 minutes"));
    let [left] = app.asking.make_contiguous() else { panic!("one left") };
    assert_eq!(left.id, "0003");
    app.refusing[0].1 = ago(301.0).unwrap();
    asks("0005", "ENG-61", &decision("ENG-61", "Another"));
    app.take_inbox();
    assert_eq!(app.asking.len(), 2);
}

/// One that asks again each time it's declined has only one waiting: it can be declined for good
/// from the second on.
#[test]
fn a_session_that_keeps_asking_can_be_declined_for_a_while() {
    let mut app = opened(&decision("ENG-61", "Rule 1"));
    armed(&mut app);
    assert!(!draw(&mut app, 120, 60).contains("ctrl+x"));
    app.on_key(key(KeyCode::Esc));
    asks("0002", "ENG-61", &decision("ENG-61", "Rule 2"));
    app.take_inbox();
    app.ask_next();
    armed(&mut app);
    let screen = draw(&mut app, 120, 60);
    assert!(screen.contains("ctrl+x decline it and any more"), "{screen}");
}
