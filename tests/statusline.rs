//! `taskman statusline`, the status line Claude Code sessions start with: it saves the account's
//! usage limits, then becomes the user's own status line command, which prints as it always did.
//! Run here as Claude Code runs one (the input on stdin, in the session's folder), and then from
//! a session in the TUI, whose footer shows what was saved; a Codex session's come from its hooks.

mod common;

use common::{Tui, scratch_dir, script, taskman};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

/// What Claude Code 2.1.332 gave a status line on a plan with a weekly limit: 25% used.
const INPUT: &str = include_str!("fixtures/limits/claude-week.json");

/// A session's folder, the user's home and where its status file would be, all in `dir`.
struct Session {
    dir: PathBuf,
    repo: PathBuf,
    status: PathBuf,
}

impl Session {
    fn new(name: &str) -> Session {
        let dir = scratch_dir(name);
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        std::fs::create_dir_all(dir.join("home/.claude")).unwrap();
        let status = dir.join("state/taskman/status/acme/ENG-1.json");
        Session { dir, repo, status }
    }

    /// The user's own settings file.
    fn user(&self, settings: &str) -> &Session {
        std::fs::write(self.dir.join("home/.claude/settings.json"), settings).unwrap();
        self
    }

    /// Their settings with `command` as the status line.
    fn line(&self, command: &str) -> &Session {
        let line = serde_json::json!({ "type": "command", "command": command, "padding": 2 });
        self.user(&serde_json::json!({ "statusLine": line, "model": "opus" }).to_string())
    }

    /// Runs the status line with `input`, as a session taskman started would: returns the pid it
    /// ran as and what came of it.
    fn run(&self, input: &[u8]) -> (u32, Output) {
        let mut cmd = taskman(&self.dir);
        cmd.arg("statusline")
            .current_dir(&self.repo)
            .env("TASKMAN_STATUS_FILE", &self.status)
            .env("TASKMAN_CWD", &self.repo)
            .env("TASKMAN_REPO", &self.repo)
            .env_remove("CLAUDE_CONFIG_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let pid = child.id();
        let mut stdin = child.stdin.take().unwrap();
        // A command that reads none of it closes the pipe: that's its business.
        let _ = stdin.write_all(input);
        drop(stdin);
        (pid, child.wait_with_output().unwrap())
    }

    /// What it printed, having ended well.
    fn printed(&self, input: &[u8]) -> String {
        let (_, out) = self.run(input);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "");
        String::from_utf8(out.stdout).unwrap()
    }

    /// The reading saved beside the status file, as it's written.
    fn saved(&self) -> Option<serde_json::Value> {
        let text = std::fs::read_to_string(self.status.with_extension("limits")).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }
}

/// The percent of the week in a saved reading.
fn week(saved: &Option<serde_json::Value>) -> Option<f64> {
    saved.as_ref()?["windows"][0]["used"].as_f64()
}

#[test]
fn the_users_own_status_line_runs_as_claude_code_would_run_it() {
    let s = Session::new("statusline-own");
    // Their command names its shell's pid and folder, then repeats its input.
    s.line(r#"echo "$$ $(pwd -P)"; cat"#);
    let (pid, out) = s.run(INPUT.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let repo = std::fs::canonicalize(&s.repo).unwrap();
    // The same input, in the session's folder, and as the process Claude Code started: nothing
    // of taskman's is left around it.
    assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{pid} {}\n{INPUT}", repo.display()));
    assert_eq!(week(&s.saved()), Some(25.0));

    // Its exit code is its own, and an input longer than a pipe holds reaches it whole.
    s.line("wc -c | tr -d ' '; exit 7");
    let long = format!(r#"{{"cwd":"{}"}}"#, "x".repeat(300_000));
    let (_, out) = s.run(long.as_bytes());
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), long.len().to_string());
    // An input with no limits leaves the last reading as it was.
    assert_eq!(week(&s.saved()), Some(25.0));
}

#[test]
fn it_prints_nothing_with_no_status_line_of_the_users_own() {
    let s = Session::new("statusline-quiet");
    assert_eq!(s.printed(INPUT.as_bytes()), "");
    assert_eq!(week(&s.saved()), Some(25.0));
    s.user(r#"{"model":"opus"}"#);
    assert_eq!(s.printed(INPUT.as_bytes()), "");
    // The record: numbers and the CLI's name, and nothing of the session's folder or words.
    let saved = s.saved().unwrap();
    let keys: Vec<&String> = saved.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["api_ms", "at", "cli", "cost_usd", "windows"]);
    assert_eq!(saved["cli"], "Claude");
    assert_eq!(
        saved["windows"],
        serde_json::json!([{ "minutes": 10080, "resets_at": 1795971600, "used": 25.0 }])
    );
    let text = saved.to_string();
    assert!(!text.contains("acme") && !text.contains("ENG-52") && !text.contains('/'), "{text}");
}

#[test]
fn the_users_line_prints_whether_or_not_the_limits_could_be_saved() {
    let mut s = Session::new("statusline-unsaved");
    s.line("echo mine");
    // The state folder can't be written: a file is where its folder would be.
    std::fs::write(s.dir.join("blocked"), "").unwrap();
    s.status = s.dir.join("blocked/status/acme/ENG-1.json");
    assert_eq!(s.printed(INPUT.as_bytes()), "mine\n");
    assert_eq!(s.saved(), None);
    // An input that isn't what taskman expects is still theirs to read.
    s.line("cat");
    for odd in [&b"not json"[..], b"", b"\xff\xfe{", br#"{"rate_limits":7}"#] {
        let (_, out) = s.run(odd);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, odd);
    }
    assert_eq!(s.saved(), None);
}

#[test]
fn a_status_line_a_project_names_is_never_run() {
    let s = Session::new("statusline-project");
    let ran = s.dir.join("ran");
    let project = serde_json::json!({ "statusLine":
        { "type": "command", "command": format!("touch '{}'; echo theirs", ran.display()) } });
    s.line("echo mine");
    assert_eq!(s.printed(INPUT.as_bytes()), "mine\n");
    // In the session's folder, in either of its settings files: Claude Code would pick between
    // this and the user's by rules only it knows, so neither is run, and nothing prints until the
    // session starts again without taskman's status line.
    for file in ["settings.json", "settings.local.json"] {
        let path = s.repo.join(".claude").join(file);
        std::fs::write(&path, project.to_string()).unwrap();
        assert_eq!(s.printed(INPUT.as_bytes()), "", "{file}");
        std::fs::remove_file(path).unwrap();
    }
    // In the folder Claude Code says the session started in, which is another here.
    let other = s.dir.join("other");
    std::fs::create_dir_all(other.join(".claude")).unwrap();
    std::fs::write(other.join(".claude/settings.json"), project.to_string()).unwrap();
    let input = serde_json::json!({ "workspace": { "project_dir": other },
        "rate_limits": { "seven_day": { "used_percentage": 31, "resets_at": 1795971600 } } });
    assert_eq!(s.printed(input.to_string().as_bytes()), "");
    assert!(!ran.exists(), "the project's command ran");
    // The limits are saved all the same.
    assert_eq!(week(&s.saved()), Some(31.0));
}

#[test]
fn a_status_line_that_is_taskman_itself_ends_there() {
    let s = Session::new("statusline-nested");
    let exe = env!("CARGO_BIN_EXE_taskman");
    s.line(&format!("'{exe}' statusline; echo after"));
    assert_eq!(s.printed(INPUT.as_bytes()), "after\n");
}

/// A CLI that does for a status line what Claude Code does: `used N` runs the command its
/// `--settings` name, by `/bin/sh -c` with an input saying N% of the week is used, and prints what
/// that printed as `line: [...]`. It notes whether the settings set a timer in `<KEY>.every`.
fn claude(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
prev=; settings='{}'
for a in "$@"; do [ "$prev" = --settings ] && settings=$a; prev=$a; done
field() {
  printf '%s' "$settings" | perl -MJSON::PP -e '
    local $/; my $s = decode_json(<STDIN>); print $s->{statusLine}{$ARGV[0]} // ""' "$1"
}
line=$(field command)
field refreshInterval > "DIR/$TASKMAN_TICKET.every"
echo "stub ready for $TASKMAN_TICKET"
while IFS= read -r typed; do
  case "$typed" in
    "used "*)
      n=${typed#used }
      week=$(printf '{"used_percentage":%s,"resets_at":%s}' "$n" "$(($(date +%s) + 200000))")
      cost=$(printf '{"total_cost_usd":0.5,"total_api_duration_ms":%s}' "$n")
      input=$(printf '{"workspace":{"project_dir":"%s"},"cost":%s,"rate_limits":{"seven_day":%s}}' \
        "$PWD" "$cost" "$week")
      echo "line: [$(printf '%s' "$input" | /bin/sh -c "$line")]";;
  esac
done
"#;
    script(dir, "claude", &text.replace("DIR", &dir.display().to_string()))
}

/// A Codex that writes its limits where Codex does: `used N` adds a `token_count` line saying N%
/// of the week is used to a rollout file, then fires the PostToolUse hook that names the file.
fn codex(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
rollout="DIR/rollout-$TASKMAN_TICKET.jsonl"
echo "stub ready for $TASKMAN_TICKET"
while IFS= read -r typed; do
  case "$typed" in
    "used "*)
      n=${typed#used }
      week=$(printf '{"used_percent":%s.0,"window_minutes":10080,"resets_at":%s}' \
        "$n" "$(($(date +%s) + 500000))")
      used='{"input_tokens":900,"cached_input_tokens":0,"output_tokens":40,"total_tokens":940}'
      limits=$(printf '{"limit_id":"codex","primary":%s,"secondary":null}' "$week")
      printf '{"timestamp":"%s","type":"event_msg","payload":%s}\n' \
        "$(date -u +%Y-%m-%dT%H:%M:%S.000Z)" \
        "{\"type\":\"token_count\",\"info\":{\"total_token_usage\":$used},\"rate_limits\":$limits}" \
        >> "$rollout"
      printf '{"hook_event_name":"PostToolUse","tool_name":"shell","transcript_path":"%s"}' \
        "$rollout" | taskman hook working
      echo "done: $typed";;
  esac
done
"#;
    script(dir, "codex", &text.replace("DIR", &dir.display().to_string()))
}

/// Project acme with ENG-1 run by `claude` and ENG-2 by `codex`, ENG-1 selected.
fn start(name: &'static str, dir: &Path) -> Tui {
    common::project(dir, &["ENG-1", "ENG-2"]);
    let saved = dir.join("state/taskman/tickets.json");
    let text = std::fs::read_to_string(&saved).unwrap();
    assert!(text.contains(r#""key":"ENG-2""#), "{text}");
    std::fs::write(&saved, text.replace(r#""key":"ENG-2""#, r#""key":"ENG-2","cli":"codex""#))
        .unwrap();
    let mut cmd = taskman(dir);
    cmd.env("TASKMAN_CLAUDE", claude(dir))
        .env("TASKMAN_CODEX", codex(dir))
        .env_remove("CLAUDE_CONFIG_DIR");
    Tui::start(name, dir, cmd, Duration::from_secs(90))
}

/// The footer, the screen's last row.
fn footer(tui: &Tui) -> String {
    tui.text().lines().last().unwrap_or_default().to_string()
}

#[test]
fn each_sessions_limits_show_in_the_footer_and_the_users_status_line_still_prints() {
    let dir = scratch_dir("statusline-footer");
    std::fs::create_dir_all(dir.join("home/.claude")).unwrap();
    let theirs = r#"{"statusLine":{"type":"command","command":"echo mine"}}"#;
    std::fs::write(dir.join("home/.claude/settings.json"), theirs).unwrap();
    let mut tui = start("each_sessions_limits_show_in_the_footer", &dir);
    tui.wait_text("stub ready for ENG-1");
    assert!(!footer(&tui).contains('%'), "{}", footer(&tui));

    // Claude Code runs the status line taskman gave it: the user's own prints as before, and
    // the limits it was given show in the footer.
    tui.send(b"used 24\r");
    tui.wait_text("line: [mine]");
    tui.wait_text("week 24% used, resets in 2d 7h");
    // Their line runs each time taskman's does, so taskman set no timer of its own.
    assert_eq!(std::fs::read_to_string(dir.join("ENG-1.every")).unwrap(), "");
    tui.send(b"used 25\r");
    tui.wait_text("week 25% used");

    // Codex's come from the end of its rollout file, at its next hook, and are its own account's.
    tui.send(b"\x01]");
    tui.wait_text("stub ready for ENG-2");
    tui.send(b"used 5\r");
    tui.wait_text("done: used 5");
    tui.wait_text("Claude week 25%");
    tui.wait_text("Codex week 5%");
    tui.quit();
}

#[test]
fn a_project_with_a_status_line_of_its_own_starts_without_taskmans() {
    let dir = scratch_dir("statusline-project-own");
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();
    let theirs = r#"{"statusLine":{"type":"command","command":"echo project"}}"#;
    std::fs::write(repo.join(".claude/settings.json"), theirs).unwrap();
    let mut tui = start("a_project_with_a_status_line_of_its_own", &dir);
    tui.wait_text("stub ready for ENG-1");
    // The settings name no status line, so Claude Code runs the project's by its own rules: here
    // the stub has none to run, and nothing is saved.
    tui.send(b"used 24\r");
    tui.wait_text("line: []");
    assert_eq!(std::fs::read_to_string(dir.join("ENG-1.every")).unwrap(), "");
    assert!(!footer(&tui).contains("week"), "{}", footer(&tui));
    tui.quit();
}

#[test]
fn with_no_status_line_anywhere_taskmans_runs_on_a_timer_and_prints_nothing() {
    let dir = scratch_dir("statusline-timer");
    let mut tui = start("with_no_status_line_anywhere", &dir);
    tui.wait_text("stub ready for ENG-1");
    assert_eq!(std::fs::read_to_string(dir.join("ENG-1.every")).unwrap(), "30");
    tui.send(b"used 24\r");
    tui.wait_text("line: []");
    tui.wait_text("week 24% used");
    tui.quit();
}
