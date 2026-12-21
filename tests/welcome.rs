//! The first run: Enter on the welcome screen starts a session in the home folder, and Enters
//! pressed on its heels, or before the CLI has drawn, never answer its question about trusting that
//! folder.

mod common;

use common::{Tui, scratch_dir, script, taskman};
use std::path::Path;
use std::time::{Duration, Instant};

/// A CLI that asks to trust its folder in Claude Code's words, once `ready` (shell) is done, and
/// notes the answer and where it runs.
fn asking_cli(dir: &Path, ready: &str) -> std::path::PathBuf {
    let text = r#"#!/bin/sh
READY
printf ' Quick safety check: Is this a project you created or one you trust?\n\n'
printf ' > Yes, I trust this folder\n   No, exit\n\n Enter to confirm\n'
IFS= read -r line
pwd -P > 'DIR/answered'
printf '\033[2J\033[H'
echo "stub ready for $TASKMAN_TICKET"
while :; do sleep 0.1; done
"#;
    script(dir, "claude", &text.replace("READY", ready).replace("DIR", &dir.display().to_string()))
}

/// Sends `keys`, again each few seconds, until `done`: an Enter too soon after the screen came up,
/// or after another key, isn't taken.
fn press_until(tui: &mut Tui, keys: &[u8], what: &str, done: impl Fn(&str) -> bool) {
    let limit = Instant::now() + Duration::from_secs(40);
    while !done(&tui.text()) {
        assert!(Instant::now() < limit, "{what}:\n{}", tui.text());
        tui.send(keys);
        let again = Instant::now() + Duration::from_secs(3);
        while Instant::now() < again && !done(&tui.text()) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn names(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).unwrap().flatten();
    let mut names: Vec<_> = entries.map(|e| e.file_name().display().to_string()).collect();
    names.sort();
    names
}

#[test]
fn enter_starts_a_session_in_the_home_folder_and_leaves_its_question_to_the_user() {
    let dir = scratch_dir("welcome");
    let mut cmd = taskman(&dir);
    cmd.env("TASKMAN_CLAUDE", asking_cli(&dir, ":"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"));
    let home = dir.join("home");
    let before = names(&home);
    let mut tui = Tui::start("welcome", &dir, cmd, Duration::from_secs(90));
    tui.wait_text("start Claude in your home folder (~)");
    // Pressed three times at once: one project, one agent, and nothing for the session.
    press_until(&mut tui, b"\r\r\r", "no session started", |s| !s.contains("Welcome to taskman"));
    tui.wait_text("Yes, I trust this folder");
    let saved = std::fs::read_to_string(dir.join("state/taskman/tickets.json")).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["projects"].as_array().unwrap().len(), 1, "{saved}");
    assert_eq!(saved["projects"][0]["name"], "home");
    assert_eq!(saved["tickets"].as_array().unwrap().len(), 1, "{saved}");
    assert_eq!(saved["tickets"][0]["key"], "home-main");
    assert!(!dir.join("answered").exists(), "an Enter answered the question");
    assert_eq!(names(&home), before, "taskman wrote to the home folder");

    // The user's own answer, after a moment, goes through.
    press_until(&mut tui, b"\r", "the answer never arrived", |s| {
        s.contains("stub ready for home-main")
    });
    let ran_in = std::fs::read_to_string(dir.join("answered")).unwrap();
    assert_eq!(Path::new(ran_in.trim()), std::fs::canonicalize(&home).unwrap());
    tui.quit();
}

/// A CLI slow to draw: an Enter pressed at its empty pane, long after the one that started it, is
/// dropped rather than left in its terminal for the question to find.
#[test]
fn an_enter_before_the_cli_draws_does_not_answer_its_question() {
    let dir = scratch_dir("welcome-slow");
    let mut cmd = taskman(&dir);
    let cli = asking_cli(&dir, "until [ -e 'DIR/ask' ]; do sleep 0.05; done");
    cmd.env("TASKMAN_CLAUDE", cli).env("CLAUDE_CONFIG_DIR", dir.join("claude-config"));
    let mut tui = Tui::start("welcome-slow", &dir, cmd, Duration::from_secs(90));
    tui.wait_text("start Claude in your home folder (~)");
    press_until(&mut tui, b"\r", "no session started", |s| s.contains("Starting Claude"));
    // Longer than keys are held once a session shows, and well within how long it's waited for.
    std::thread::sleep(Duration::from_secs(2));
    tui.send(b"\r");
    tui.wait_text("Keys ignored: the session is still starting");
    std::fs::write(dir.join("ask"), "").unwrap();
    tui.wait_text("Yes, I trust this folder");
    // Had the Enter been left in the terminal, the CLI would read it at once.
    std::thread::sleep(Duration::from_millis(500));
    assert!(!dir.join("answered").exists(), "an Enter answered the question");
    press_until(&mut tui, b"\r", "the answer never arrived", |s| {
        s.contains("stub ready for home-main")
    });
    tui.quit();
}
