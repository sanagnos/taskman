//! Toasts: how long each level stays, what an error does to later ones, and the log.

use super::*;
use crate::app::toasts::{LOG_CAP, Level};
use std::time::{Duration, Instant};

/// Makes the toast showing `secs` seconds old, and runs the clock the tick runs.
fn age_toast(app: &mut App, secs: u64) {
    let at = Instant::now().checked_sub(Duration::from_secs(secs)).unwrap();
    app.toast.as_mut().unwrap().at = at;
    app.expire_toast();
}

/// The notice of a limit in the config file that isn't one waits for the footer to be free, so
/// it's seen whatever else the start has to say: under the warning that taskman didn't quit
/// cleanly, raised before it or after, it shows once that one has had its time; under an error,
/// once a key has dismissed it. Shown, it stays until a key, whatever toasts meanwhile.
#[test]
fn the_notice_of_an_odd_limit_waits_for_the_footer_to_be_free() {
    let crashed = "taskman didn't quit cleanly last time: it was killed or crashed";
    let odd = "not valid, so not in force · fix them in the file, or save Settings (ctrl+a ,) → \
               General to drop them: claude_limit_percent";
    for notice_first in [true, false] {
        let mut app = acme_app();
        app.config.claude_limit_percent = Some(serde_json::json!("80"));
        if notice_first {
            app.say_odd_limits();
            app.warn(crashed);
        } else {
            app.warn(crashed);
            app.say_odd_limits();
        }
        app.expire_toast();
        assert_eq!(toast(&app), Some(crashed), "{notice_first}");
        age_toast(&mut app, 5);
        let said = toast(&app).unwrap_or_else(|| panic!("the notice was lost ({notice_first})"));
        assert!(said.starts_with("Limits in ") && said.ends_with(odd), "{said}");
        // It stays from there, as an error does: past any time, and under whatever toasts
        // meanwhile, which goes to the log. A key dismisses it.
        age_toast(&mut app, 600);
        app.warn("Claude limit reached");
        app.toast("Marked as read");
        app.expire_toast();
        assert!(toast(&app).is_some_and(|said| said.ends_with(odd)), "{:?}", toast(&app));
        assert_eq!(app.toast_log[0].msg, "Marked as read");
        app.on_key(key(KeyCode::Esc));
        app.expire_toast();
        assert_eq!(toast(&app), None, "said once");
        assert!(app.toast_log.iter().any(|l| l.level == Level::Error && l.msg.ends_with(odd)));
    }
    // An error stays until a key: the notice comes after it, not into the log unseen.
    let mut app = acme_app();
    app.config.claude_cap_usd = Some(serde_json::json!("500"));
    app.error("Couldn't read spend.json");
    app.say_odd_limits();
    age_toast(&mut app, 600);
    assert_eq!(toast(&app), Some("Couldn't read spend.json"));
    assert!(app.toast_log.iter().all(|l| !l.msg.contains("claude_cap_usd")));
    app.on_key(key(KeyCode::Esc));
    app.expire_toast();
    let said = toast(&app).unwrap();
    assert!(said.ends_with("→ General to drop them: claude_cap_usd"), "{said}");
    // A failed save is said again whenever the footer is free, for as long as it fails: the
    // notice goes before it, once, or it would wait as long.
    let mut app = acme_app();
    app.config.claude_limit_percent = Some(serde_json::json!("80"));
    app.save_errors[0] = Some("Couldn't save tickets.json".into());
    app.say_odd_limits();
    app.expire_toast();
    assert!(toast(&app).unwrap().ends_with(odd), "{:?}", toast(&app));
    age_toast(&mut app, 5);
    assert!(toast(&app).unwrap().ends_with(odd), "it stays for a key");
    app.on_key(key(KeyCode::Esc));
    app.expire_toast();
    assert_eq!(toast(&app), Some("Couldn't save tickets.json"));
}

#[test]
fn an_info_toast_clears_after_four_seconds() {
    let mut app = acme_app();
    app.toast("Marked as read");
    age_toast(&mut app, 3);
    assert_eq!(toast(&app), Some("Marked as read"));
    age_toast(&mut app, 5);
    assert_eq!(toast(&app), None);
}

#[test]
fn an_error_stays_past_five_seconds_and_clears_on_the_next_key() {
    let mut app = acme_app();
    app.error("Couldn't write the history");
    age_toast(&mut app, 5);
    assert_eq!(toast(&app), Some("Couldn't write the history"));
    age_toast(&mut app, 600);
    assert_eq!(toast(&app), Some("Couldn't write the history"));
    app.on_key(key(KeyCode::Esc));
    assert_eq!(toast(&app), None);
    // The key that raises an error doesn't clear it.
    app.on_key(ctrl('a'));
    app.on_key(key(KeyCode::Char('%')));
    assert_eq!(toast(&app).map(|t| t.contains("isn't a command")), Some(true));
}

#[test]
fn a_warning_clears_like_an_info_toast() {
    let mut app = acme_app();
    app.warn("No PR found for this ticket yet");
    age_toast(&mut app, 5);
    assert_eq!(toast(&app), None);
}

#[test]
fn a_later_toast_does_not_hide_an_error_but_is_logged() {
    let mut app = acme_app();
    app.error("Couldn't create ENG-70's worktree");
    app.toast("Marked as read");
    app.warn("No links in this session");
    assert_eq!(toast(&app), Some("Couldn't create ENG-70's worktree"));
    // Another error does replace it.
    app.error("Couldn't write the history");
    assert_eq!(toast(&app), Some("Couldn't write the history"));
    let log: Vec<_> = app.toast_log.iter().map(|l| (l.level, l.msg.as_str())).collect();
    assert_eq!(
        log,
        [
            (Level::Error, "Couldn't write the history"),
            (Level::Warn, "No links in this session"),
            (Level::Info, "Marked as read"),
            (Level::Error, "Couldn't create ENG-70's worktree"),
        ]
    );
}

#[test]
fn the_log_keeps_the_last_200_and_one_entry_for_a_repeat() {
    let mut app = acme_app();
    for n in 0..LOG_CAP + 25 {
        app.toast(format!("Toast {n}"));
    }
    assert_eq!(app.toast_log.len(), LOG_CAP);
    assert_eq!(app.toast_log.front().unwrap().msg, format!("Toast {}", LOG_CAP + 24));
    assert_eq!(app.toast_log.back().unwrap().msg, "Toast 25");
    app.toast("Toast again");
    app.toast("Toast again");
    assert_eq!(app.toast_log.len(), LOG_CAP);
    assert_eq!(app.toast_log[1].msg, format!("Toast {}", LOG_CAP + 24));
}

#[test]
fn prefix_tilde_lists_the_notices_and_any_other_key_closes_it() {
    let mut app = acme_app();
    prefix(&mut app, KeyCode::Char('~'));
    assert!(matches!(app.mode, Mode::Normal));
    assert_eq!(toast(&app), Some("Nothing has been shown yet"));
    prefix(&mut app, KeyCode::Char('~'));
    assert!(matches!(app.mode, Mode::Log(_)), "the first toast is in the log");
    let screen = draw(&mut app, 80, 24);
    assert!(screen.contains("Nothing has been shown yet"), "{screen}");
    app.on_key(key(KeyCode::Char('x')));
    assert!(matches!(app.mode, Mode::Normal));
}

#[test]
fn prefix_tilde_with_shift_held_lists_the_notices_too() {
    // A kitty keyboard protocol terminal may report ~ with SHIFT; the loop normalizes it.
    let mut app = acme_app();
    app.toast("Marked as read");
    app.on_key(ctrl('a'));
    app.on_key(crate::keys::normalize(crossterm::event::KeyEvent::new(
        KeyCode::Char('~'),
        KeyModifiers::SHIFT,
    )));
    assert!(matches!(app.mode, Mode::Log(_)), "{:?}", toast(&app));
}

#[test]
fn prefix_shift_l_no_longer_lists_the_notices() {
    let mut app = acme_app();
    prefix(&mut app, KeyCode::Char('L'));
    assert!(matches!(app.mode, Mode::Normal));
    assert!(toast(&app).is_some_and(|t| t.contains("L isn't a command")), "{:?}", toast(&app));
}

#[test]
fn the_log_scrolls_when_it_does_not_fit() {
    let mut app = acme_app();
    for n in 0..60 {
        app.toast(format!("Toast {n}"));
    }
    prefix(&mut app, KeyCode::Char('~'));
    let screen = draw(&mut app, 80, 24);
    assert!(screen.contains("Toast 59") && !screen.contains("Toast 0 "), "{screen}");
    assert!(screen.contains("of 60"), "{screen}");
    app.on_key(key(KeyCode::End));
    let screen = draw(&mut app, 80, 24);
    assert!(screen.contains("Toast 0") && screen.contains("47-60 of 60"), "{screen}");
    assert!(matches!(app.mode, Mode::Log(_)));
}

#[test]
fn a_failed_background_job_toasts_an_error() {
    let mut app = acme_app();
    app.tx.send(Msg::Toast(Level::Error, "Couldn't open a tmux window: no server".into())).unwrap();
    app.drain_messages();
    assert_eq!(app.toast.as_ref().unwrap().level, Level::Error);
}

#[test]
fn a_toast_calls_for_a_frame_as_it_shows_and_as_it_clears() {
    use std::sync::atomic::Ordering;
    let mut app = acme_app();
    app.take_redraw();
    app.toast("Marked as read");
    assert!(app.dirty.load(Ordering::Relaxed));
    app.take_redraw();
    age_toast(&mut app, 3);
    assert!(!app.dirty.load(Ordering::Relaxed), "nothing changed");
    age_toast(&mut app, 5);
    assert!(app.dirty.load(Ordering::Relaxed), "cleared");
}
