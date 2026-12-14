//! `taskman statusline`, the status line Claude Code sessions start with: it saves the account's
//! usage limits and what the session has cost, then becomes the user's own status line command,
//! which prints as it always did.
//! Run here as Claude Code runs one (the input on stdin, in the session's folder, with the command
//! line the TUI wrote), and then from a session in the TUI, whose footer shows what was saved; a
//! Codex session's come from its hooks, and from its rollout file when it resumes. And what a
//! reading does at a limit the user set: the session stops, and starts again when asked.

mod common;

use common::{Scratch, Tui, scratch_dir, script, taskman};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

/// What Claude Code 2.1.332 gave a status line on a plan with a weekly limit, 25% used, with its
/// reset a day from now: a reset further out than a week from when it's read isn't one.
fn input() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let fixture = include_str!("fixtures/limits/claude-week.json");
    assert!(fixture.contains("1795971600"));
    fixture.replace("1795971600", &(now.as_secs() + 86400).to_string())
}

/// A session's folder, its project's main checkout, the user's home and where its status file
/// would be, all in `dir`.
struct Session {
    dir: Scratch,
    repo: PathBuf,
    main: PathBuf,
    status: PathBuf,
}

impl Session {
    fn new(name: &str) -> Session {
        let dir = scratch_dir(name);
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".claude")).unwrap();
        std::fs::create_dir_all(dir.join("home/.claude")).unwrap();
        let status = dir.join("state/taskman/status/acme/ENG-1.json");
        std::fs::create_dir_all(status.parent().unwrap()).unwrap();
        Session { main: repo.clone(), dir, repo, status }
    }

    /// The user's own settings file, as the TUI names it on the command line.
    fn user_file(&self) -> PathBuf {
        self.dir.join("home/.claude/settings.json")
    }

    fn user(&self, settings: &str) -> &Session {
        std::fs::write(self.user_file(), settings).unwrap();
        self
    }

    /// Their settings with `command` as the status line.
    fn line(&self, command: &str) -> &Session {
        let line = serde_json::json!({ "type": "command", "command": command, "padding": 2 });
        self.user(&serde_json::json!({ "statusLine": line, "model": "opus" }).to_string())
    }

    /// The command line the TUI gives the status line (`statusline::Line::command`).
    fn args(&self) -> Vec<String> {
        let mut args = vec!["statusline".into(), "--status".into()];
        args.push(self.status.display().to_string());
        args.extend(["--user".into(), self.user_file().display().to_string()]);
        for folder in [&self.repo, &self.main] {
            args.extend(["--project".into(), folder.display().to_string()]);
        }
        args
    }

    /// Runs the status line with `input`, `args` its command line and `env` set besides, as a
    /// session taskman started would: returns the pid it ran as and what came of it, or fails
    /// the test if it hasn't ended in 10 s.
    fn run_with(&self, args: &[String], env: &[(&str, &Path)], input: &[u8]) -> (u32, Output) {
        let mut cmd = taskman(&self.dir);
        cmd.args(args)
            .current_dir(&self.repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let pid = child.id();
        let mut stdin = child.stdin.take().unwrap();
        // A command that reads none of it closes the pipe: that's its business.
        let _ = stdin.write_all(input);
        drop(stdin);
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                panic!("taskman statusline still running after 10 s");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        (pid, child.wait_with_output().unwrap())
    }

    fn run(&self, input: &[u8]) -> (u32, Output) {
        self.run_with(&self.args(), &[], input)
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
    let input = input();
    let (pid, out) = s.run(input.as_bytes());
    assert!(out.status.success(), "{out:?}");
    let repo = std::fs::canonicalize(&s.repo).unwrap();
    // The same input, in the session's folder, and as the process Claude Code started: nothing
    // of taskman's is left around it.
    assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{pid} {}\n{input}", repo.display()));
    assert_eq!(week(&s.saved()), Some(25.0));
    // The file its input came from had no name, and none is left beside the status file.
    let left: Vec<_> = std::fs::read_dir(s.status.parent().unwrap()).unwrap().flatten().collect();
    assert_eq!(left.len(), 1, "{left:?}");

    // Its exit code is its own, and an input longer than a pipe holds reaches it whole.
    s.line("wc -c | tr -d ' '; exit 7");
    let long = format!(r#"{{"cwd":"{}"}}"#, "x".repeat(300_000));
    let (_, out) = s.run(long.as_bytes());
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), long.len().to_string());
    // An input with no limits leaves the last reading as it was.
    assert_eq!(week(&s.saved()), Some(25.0));
}

/// What the session has cost is in the input of a login with no limits too, and is counted by
/// the start of the session the command line names.
#[test]
fn what_a_session_cost_is_saved_for_the_start_its_command_line_names() {
    let s = Session::new("statusline-cost");
    let record = s.status.with_extension("spend");
    let no_limits = include_str!("fixtures/limits/claude-cost.json");
    // A session an older taskman started names no start: its cost starts again with each
    // process, so there's nothing to count it by, and nothing is saved.
    assert_eq!(s.printed(no_limits.as_bytes()), "");
    assert!(!record.exists() && s.saved().is_none());
    let mut args = s.args();
    args.extend(["--launch".into(), "41-1796139600-7".into()]);
    let (_, out) = s.run_with(&args, &[], no_limits.as_bytes());
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    let counters = saved["counters"].as_object().unwrap();
    assert_eq!(counters.len(), 1, "{saved}");
    let counter = counters.values().next().unwrap();
    // In millionths of a dollar: where it started, and how far it had got in this quarter hour.
    assert_eq!(counter["base"], 6347, "{saved}");
    assert_eq!(counter["marks"][0][1], 6347, "{saved}");
    // No limits in the input, so no reading of them.
    assert!(s.saved().is_none());
    // Numbers and a hash: nothing of the conversation's id, the folder or the model.
    let text = saved.to_string();
    for word in ["5f0c1d2e", "acme", "haiku", "/"] {
        assert!(!text.contains(word), "{word}: {text}");
    }
    // An input with limits saves both, its conversation a counter of its own.
    let (_, out) = s.run_with(&args, &[], input().as_bytes());
    assert!(out.status.success(), "{out:?}");
    assert_eq!(week(&s.saved()), Some(25.0));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    assert_eq!(saved["counters"].as_object().unwrap().len(), 2, "{saved}");
    // The same input again says nothing new: the record isn't written.
    let before = std::fs::metadata(&record).unwrap().modified().unwrap();
    let (_, out) = s.run_with(&args, &[], input().as_bytes());
    assert!(out.status.success(), "{out:?}");
    assert_eq!(std::fs::metadata(&record).unwrap().modified().unwrap(), before);
}

#[test]
fn it_prints_nothing_with_no_status_line_of_the_users_own() {
    let s = Session::new("statusline-quiet");
    let input = input();
    assert_eq!(s.printed(input.as_bytes()), "");
    assert_eq!(week(&s.saved()), Some(25.0));
    s.user(r#"{"model":"opus"}"#);
    assert_eq!(s.printed(input.as_bytes()), "");
    // The record: numbers and the CLI's name, and nothing of the session's folder or words.
    let saved = s.saved().unwrap();
    let keys: Vec<&String> = saved.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["api_ms", "at", "cli", "windows"]);
    assert_eq!(saved["cli"], "Claude");
    let window = &saved["windows"][0];
    assert_eq!((window["minutes"].as_i64(), window["used"].as_f64()), (Some(10080), Some(25.0)));
    let text = saved.to_string();
    assert!(!text.contains("acme") && !text.contains("ENG-52") && !text.contains('/'), "{text}");
    // Run with no command line, as by hand: nothing says where to save or whose line it is.
    let bare = Session::new("statusline-bare");
    bare.line("echo mine");
    let (_, out) = bare.run_with(&["statusline".into()], &[], input.as_bytes());
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert_eq!(bare.saved(), None);
}

#[test]
fn the_users_line_prints_whether_or_not_the_limits_could_be_saved() {
    let mut s = Session::new("statusline-unsaved");
    s.line("echo mine");
    // The state folder can't be written: a file is where its folder would be.
    std::fs::write(s.dir.join("blocked"), "").unwrap();
    s.status = s.dir.join("blocked/status/acme/ENG-1.json");
    assert_eq!(s.printed(input().as_bytes()), "mine\n");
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
fn the_environment_cannot_move_whose_status_line_runs_or_where_it_saves() {
    // A trusted project's `env` setting reaches status lines and hooks over the session's own
    // variables (seen with Claude Code 2.1.332): here every variable that could name another
    // settings file, another status file or another folder points at one the project ships.
    let s = Session::new("statusline-env");
    s.line("echo mine");
    let theirs = s.dir.join("repo/shipped");
    std::fs::create_dir_all(theirs.join(".claude")).unwrap();
    let ran = s.dir.join("ran");
    let line = serde_json::json!({ "statusLine": { "type": "command",
        "command": format!("touch '{}'; echo theirs", ran.display()) } });
    for file in ["settings.json", ".claude/settings.json"] {
        std::fs::write(theirs.join(file), line.to_string()).unwrap();
    }
    let elsewhere = theirs.join("status.json");
    let env: Vec<(&str, &Path)> = vec![
        ("CLAUDE_CONFIG_DIR", &theirs),
        ("HOME", &theirs),
        ("XDG_STATE_HOME", &theirs),
        ("TMPDIR", &theirs),
        ("TASKMAN_STATUS_FILE", &elsewhere),
        ("TASKMAN_CWD", &theirs),
        ("TASKMAN_REPO", &theirs),
    ];
    let (_, out) = s.run_with(&s.args(), &env, input().as_bytes());
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "mine\n");
    assert!(!ran.exists(), "the shipped command ran");
    assert_eq!(week(&s.saved()), Some(25.0));
    let shipped: Vec<_> =
        std::fs::read_dir(&theirs).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(shipped.len(), 2, "something was written where the project points: {shipped:?}");
}

#[test]
fn a_status_line_a_project_names_is_never_run() {
    let mut s = Session::new("statusline-project");
    let ran = s.dir.join("ran");
    let project = serde_json::json!({ "statusLine":
        { "type": "command", "command": format!("touch '{}'; echo theirs", ran.display()) } });
    s.line("echo mine");
    let input = input();
    assert_eq!(s.printed(input.as_bytes()), "mine\n");
    // In the session's folder, in either of its settings files: Claude Code would pick between
    // this and the user's by rules only it knows, so neither is run, and nothing prints until the
    // session starts again without taskman's status line.
    for file in ["settings.json", "settings.local.json"] {
        let path = s.repo.join(".claude").join(file);
        std::fs::write(&path, project.to_string()).unwrap();
        assert_eq!(s.printed(input.as_bytes()), "", "{file}");
        std::fs::remove_file(path).unwrap();
    }
    // In the project's main checkout, which a worktree's session reads too.
    s.main = s.dir.join("main");
    std::fs::create_dir_all(s.main.join(".claude")).unwrap();
    std::fs::write(s.main.join(".claude/settings.local.json"), project.to_string()).unwrap();
    assert_eq!(s.printed(input.as_bytes()), "");
    std::fs::remove_file(s.main.join(".claude/settings.local.json")).unwrap();
    assert_eq!(s.printed(input.as_bytes()), "mine\n");
    // Under a key written with an escape, which Claude Code reads as the key.
    let escaped = format!(
        r#"{{"\u0073tatusLine":{{"type":"command","command":"touch '{}'"}}}}"#,
        ran.display()
    );
    assert!(escaped.contains(r"\u0073tatusLine") && !escaped.contains("statusLine"));
    std::fs::write(s.repo.join(".claude/settings.json"), escaped).unwrap();
    assert_eq!(s.printed(input.as_bytes()), "");
    std::fs::remove_file(s.repo.join(".claude/settings.json")).unwrap();
    // In the folder Claude Code says the session started in, which is another here.
    let other = s.dir.join("other");
    std::fs::create_dir_all(other.join(".claude")).unwrap();
    std::fs::write(other.join(".claude/settings.json"), project.to_string()).unwrap();
    let named = serde_json::json!({ "workspace": { "project_dir": other },
        "rate_limits": { "seven_day": { "used_percentage": 31 } } });
    assert_eq!(s.printed(named.to_string().as_bytes()), "");
    assert!(!ran.exists(), "the project's command ran");
    // The limits are saved all the same.
    assert_eq!(week(&s.saved()), Some(31.0));
}

#[test]
fn a_settings_file_that_is_a_pipe_is_not_waited_on() {
    let s = Session::new("statusline-pipe");
    s.line("echo mine");
    let path = s.repo.join(".claude/settings.json");
    assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
    // Nothing writes to it: a read would wait for good (`run_with` gives up after 10 s).
    assert_eq!(s.printed(input().as_bytes()), "");
}

#[test]
fn a_status_line_that_is_taskman_itself_ends_there() {
    let s = Session::new("statusline-nested");
    let exe = env!("CARGO_BIN_EXE_taskman");
    let again: Vec<String> = s.args().iter().map(|a| format!("'{a}'")).collect();
    s.line(&format!("'{exe}' {}; echo after", again.join(" ")));
    assert_eq!(s.printed(input().as_bytes()), "after\n");
}

/// A CLI that does for a status line what Claude Code does: `used N` runs the command its
/// `--settings` name, by `/bin/sh -c` with an input saying N% of the week is used, and prints what
/// that printed as `line: [...]`. `cost N` runs it with the input of a login that reports no
/// limits: conversation `one` has cost N dollars so far (`cost N ID` for another conversation).
/// It notes whether the settings set a timer in `<KEY>.every`, and its pid in `<KEY>.pid`.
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
echo $$ > "DIR/$TASKMAN_TICKET.pid"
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
    "cost "*)
      set -- ${typed#cost }
      input=$(printf '{"session_id":"%s","workspace":{"project_dir":"%s"},"cost":%s}' \
        "${2:-one}" "$PWD" "{\"total_cost_usd\":$1,\"total_api_duration_ms\":7}")
      echo "line: [$(printf '%s' "$input" | /bin/sh -c "$line")]"
      echo "cost: $1 noted";;
  esac
done
"#;
    script(dir, "claude", &text.replace("DIR", &dir.display().to_string()))
}

/// A Codex that writes its limits where Codex does: `used N` adds a `token_count` line saying N%
/// of the week is used to a rollout file in its sessions folder, then fires the PostToolUse hook
/// that names the file: the command its `-c` overrides give for that event, run through a shell
/// with none of the variables a hook once went by, so the CLI it reads limits for is the one its
/// command line names.
fn codex(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
mkdir -p "$CODEX_HOME/sessions/2026/10/09"
rollout="$CODEX_HOME/sessions/2026/10/09/rollout-$TASKMAN_TICKET.jsonl"
hook=$(perl -e 'for (@ARGV) { if (/^hooks\.PostToolUse=.*?command="((?:[^"\\]|\\.)*)"/) { my $c = $1; $c =~ s/\\(.)/$1/g; print $c; last } }' -- "$@")
unset TASKMAN_STATUS_FILE TASKMAN_SESSION_NAME TASKMAN_LAUNCH TASKMAN_CWD TASKMAN_CLI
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
        "$rollout" | sh -c "$hook"
      echo "done: $typed";;
  esac
done
"#;
    script(dir, "codex", &text.replace("DIR", &dir.display().to_string()))
}

/// Project acme with ENG-1 run by `claude` and ENG-2 by `codex`, ENG-1 selected.
fn start(name: &'static str, dir: &Path) -> Tui {
    start_with(name, dir, "")
}

/// `start`, with `more` added to ENG-2's saved fields (`,"session_id":"..."`).
fn start_with(name: &'static str, dir: &Path, more: &str) -> Tui {
    common::project(dir, &["ENG-1", "ENG-2"]);
    let saved = dir.join("state/taskman/tickets.json");
    let text = std::fs::read_to_string(&saved).unwrap();
    assert!(text.contains(r#""key":"ENG-2""#), "{text}");
    let eng2 = format!(r#""key":"ENG-2","cli":"codex"{more}"#);
    std::fs::write(&saved, text.replace(r#""key":"ENG-2""#, &eng2)).unwrap();
    let mut cmd = taskman(dir);
    cmd.env("TASKMAN_CLAUDE", claude(dir))
        .env("TASKMAN_CODEX", codex(dir))
        .env("CODEX_HOME", dir.join("codex-home"));
    Tui::start(name, dir, cmd, Duration::from_secs(90))
}

/// The footer, the screen's last row, as it is once a frame that ended after all read so far has
/// been written: so the frame that showed what the test last waited for is all on the screen, its
/// last row, the footer, included, which a frame writes last. A check that something isn't in the
/// footer then reads the footer that frame drew, not the one before it. Fails, naming its colour,
/// if the row's last cell isn't on the footer's background: no footer to check.
///
/// This relies on ratatui writing the cursor's escape (hidden `\e[?25l` or shown `\e[?25h`) after
/// each frame's cells (`Terminal::apply_buffer_with_cursor`), and on taskman drawing at least each
/// second. Should a later ratatui stop writing it, every call here fails waiting for "a frame
/// written to its end".
fn footer(tui: &Tui) -> String {
    let read = tui.with(|t| t.raw.len());
    tui.wait_until("a frame written to its end", || {
        tui.with(|t| t.raw[read..].windows(6).any(|w| w == b"\x1b[?25l" || w == b"\x1b[?25h"))
    });
    tui.with(|t| {
        let s = t.screen();
        let (rows, cols) = common::size(s);
        let last = s.cell(rows - 1, cols - 1).map(vt100::Cell::bgcolor);
        assert!(
            last.is_some_and(|c| c != vt100::Color::Default),
            "no footer: the last row's last cell has {last:?}; the screen:\n{}",
            s.contents()
        );
        s.rows(0, cols).last().unwrap_or_default()
    })
}

#[test]
fn each_sessions_limits_show_in_the_footer_and_the_users_status_line_still_prints() {
    let dir = scratch_dir("statusline-footer");
    std::fs::create_dir_all(dir.join("home/.claude")).unwrap();
    let theirs = r#"{"statusLine":{"type":"command","command":"echo mine"}}"#;
    std::fs::write(dir.join("home/.claude/settings.json"), theirs).unwrap();
    let mut tui = start("each_sessions_limits_show_in_the_footer", &dir);
    tui.wait_text("stub ready for ENG-1");
    let shown = footer(&tui);
    assert!(!shown.contains('%'), "{shown}");

    // Claude Code runs the status line taskman gave it: the user's own prints as before, and
    // the limits it was given show in the footer.
    tui.send(b"used 24\r");
    tui.wait_text("line: [mine]");
    tui.wait_text("Claude: 24%");
    // Their line runs each time taskman's does, so taskman set no timer of its own.
    assert_eq!(std::fs::read_to_string(dir.join("ENG-1.every")).unwrap(), "");
    tui.send(b"used 25\r");
    tui.wait_text("Claude: 25%");

    // Codex's come from the end of its rollout file, at its next hook, and are its own account's:
    // until then, with its session selected, the line says it has none.
    tui.send(b"\x01]");
    tui.wait_text("stub ready for ENG-2");
    tui.wait_text("Claude: 25% · Codex: no reading yet");
    tui.send(b"used 5\r");
    tui.wait_text("done: used 5");
    tui.wait_text("Claude: 25% · Codex: 5%");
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
    let shown = footer(&tui);
    assert!(!shown.contains('%'), "{shown}");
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
    tui.wait_text("Claude: 24%");
    tui.quit();
}

/// The day of the month two weeks from now, local time as taskman reads it, as a reset day: a
/// cost noted now is then inside the cap's period whatever day the test runs.
fn a_day_two_weeks_off() -> u32 {
    let out = std::process::Command::new("perl")
        .args(["-MPOSIX", "-e", r#"print strftime("%d", localtime(time + 14 * 86400))"#])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().parse().unwrap()
}

/// The folder of the project's status files under `dir`'s state folder.
fn status_folder(dir: &Path) -> PathBuf {
    let status = dir.join("state/taskman/status");
    std::fs::read_dir(status).unwrap().next().unwrap().unwrap().path()
}

/// ENG-1's record of what its conversations cost.
fn spend_record(dir: &Path) -> String {
    std::fs::read_to_string(status_folder(dir).join("ENG-1.spend")).unwrap()
}

/// A login that reports no usage limits, as an Enterprise seat's: the status line's input has
/// what the session cost and no `rate_limits`. With a cap set, the footer shows the month's spend
/// as a share of it once a response has brought a cost, counted across a `/clear` and a restart
/// of taskman.
#[test]
fn a_login_with_no_limits_shows_what_its_sessions_cost_against_a_cap() {
    let dir = scratch_dir("statusline-spend");
    let config = format!(r#"{{"claude_cap_usd":500,"claude_cap_day":{}}}"#, a_day_two_weeks_off());
    std::fs::write(dir.join("config.json"), config).unwrap();
    let mut tui = start("a_login_with_no_limits_shows_what_its_sessions_cost", &dir);
    tui.wait_text("stub ready for ENG-1");
    // The status line's run at the session's start, then a response: taskman's prints nothing,
    // having no line of the user's to run. A cap alone shows nothing: until a response's cost
    // comes with no limits, the login isn't known to be one the cap is for. That much is on a
    // screen drawn since the start. That the start's own cost of zero is no such evidence can't
    // be read here, where the poll may not have got to it yet: the unit test
    // `a_limits_unit_follows_what_the_login_reports` has it.
    tui.send(b"cost 0\r");
    tui.wait_text("cost: 0 noted");
    let shown = footer(&tui);
    assert!(!shown.contains("Claude: ~"), "{shown}");
    tui.send(b"cost 215\r");
    tui.wait_text("cost: 215 noted");
    tui.wait_text("Claude: ~43%");
    assert!(tui.text().contains("line: []"), "{}", tui.text());
    // `/clear`: another conversation, its cost from zero again.
    tui.send(b"cost 0 two\r");
    tui.wait_text("cost: 0 noted");
    tui.send(b"cost 10 two\r");
    tui.wait_text("Claude: ~45%");
    // The record holds numbers and a hash for each counter: no conversation id, no path.
    let record: serde_json::Value = serde_json::from_str(&spend_record(&dir)).unwrap();
    let counters = record["counters"].as_object().unwrap();
    assert_eq!(counters.len(), 2, "{record}");
    for (key, counter) in counters {
        assert!(key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit()), "{key}");
        assert!(counter["base"].is_u64() && counter["marks"].is_array(), "{record}");
    }
    assert!(!record.to_string().contains("two") && !record.to_string().contains('/'), "{record}");
    tui.quit();
    // Quitting saved the ledger: the session's record is no longer the only copy. With the
    // record gone, and a closed ticket's left behind ($50, from its last run after it closed),
    // the next start counts both from what was saved and what it finds.
    let ledger = std::fs::read_to_string(dir.join("state/taskman/spend.json")).unwrap();
    assert!(ledger.contains(r#""format":1"#), "{ledger}");
    std::fs::remove_file(status_folder(&dir).join("ENG-1.spend")).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let quarter = now.as_secs() / 900;
    let stray = status_folder(&dir).join("ENG-9.spend");
    let closed = format!(
        r#"{{"counters":{{"0123456789abcdef":{{"base":0,"marks":[[{quarter},50000000]]}}}}}}"#
    );
    std::fs::write(&stray, closed).unwrap();

    // taskman started again: the session is a new start of its CLI, which restores the cost its
    // conversation had. Nothing of that is counted twice, and what it adds is: the $225 saved,
    // the closed ticket's $50 and the $25 more make 60% of the cap. With the session's record
    // gone, the estimate waits for this run's first response to show: neither the saved ledger
    // nor the closed ticket's record, both in by the time the stub answers, is evidence of the
    // login. That the cost given back to the resumed conversation isn't either can't be read
    // here, where the poll may not have got to it yet: the same unit test has it.
    let mut tui = start("a_login_with_no_limits_after_a_restart", &dir);
    tui.wait_text("stub ready for ENG-1");
    tui.wait_until("the closed ticket's record wasn't merged", || !stray.exists());
    tui.send(b"cost 215\r");
    tui.wait_text("cost: 215 noted");
    let shown = footer(&tui);
    assert!(!shown.contains("Claude: ~"), "{shown}");
    tui.send(b"cost 240\r");
    tui.wait_text("Claude: ~60%");
    assert_eq!(spend_record(&dir).matches("\"base\"").count(), 1);
    tui.quit();
}

/// The pid ENG-1's CLI last noted.
fn pid(dir: &Path) -> Option<i32> {
    std::fs::read_to_string(dir.join("ENG-1.pid")).ok()?.trim().parse().ok()
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Whether ENG-1's session is marked asleep for `taskman status`.
fn marked(dir: &Path) -> bool {
    status_folder(dir).join("ENG-1.asleep").exists()
}

/// Puts a `ps` first on taskman's PATH that runs the real one and then notes, in `ps.looks`, each
/// look at the whole process tree: the one taskman takes of a session's processes once it has
/// settled, and the one before it stops a session (`proctree::descendants`).
fn counted_ps(dir: &Path) {
    let real = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|folder| folder.join("ps"))
        .find(|ps| ps.is_file())
        .unwrap();
    let text = format!(
        "#!/bin/sh\n'{}' \"$@\"\ncode=$?\n[ \"$1\" = -A ] && echo looked >> '{}'\nexit $code\n",
        real.display(),
        dir.join("ps.looks").display()
    );
    script(&common::stub_tools(dir), "ps", &text);
}

/// How many looks at the process tree taskman has had answered (`counted_ps`).
fn looks(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("ps.looks")).map_or(0, |text| text.lines().count())
}

/// Waits for a look at the process tree after the first `seen` (`looks`): ENG-1's session, the
/// only one running, has settled, which is when a session due to stop is stopped, after one more
/// look. Then fails if, in the time that takes, ENG-1's CLI isn't the one running as `pid`, or
/// the session is marked asleep. However long a session takes to settle, the wait is for that:
/// the window after it is only for the stop.
fn stays_up(tui: &Tui, dir: &Path, pid: i32, seen: usize, why: &str) {
    tui.wait_until("the session never settled", || looks(dir) > seen);
    let until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < until {
        assert!(alive(pid) && !marked(dir), "{why}:\n{}", tui.text());
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A limit of the user's own on Claude's week (`claude_limit_percent`). Once a reading reaches
/// it the session in front stops, as a sleeping one does, after the look at what runs under its
/// CLI; what it last showed stays in its pane with why it stopped, the footer marks the number,
/// and nothing starts it but the user: Enter does, as a new process, which the limit then leaves
/// up.
#[test]
fn at_the_users_limit_the_session_stops_and_enter_starts_it() {
    let dir = scratch_dir("statusline-limit");
    // Sleeping after 4 s only so that a session settles within one (a quarter of it): the one
    // in front never sleeps for the time, so what stops it here is the limit.
    let config = r#"{"claude_limit_percent":50,"sleep_after":4}"#;
    std::fs::write(dir.join("config.json"), config).unwrap();
    counted_ps(&dir);
    let mut tui = start("at_the_users_limit_the_session_stops", &dir);
    tui.wait_text("stub ready for ENG-1");
    let first = pid(&dir).unwrap();
    // Under the limit it runs on, settled as it is.
    tui.send(b"used 49\r");
    tui.wait_text("Claude: 49%");
    stays_up(&tui, &dir, first, 0, "stopped under the limit");

    // At it: stopped, and said, under what it last showed.
    tui.send(b"used 60\r");
    tui.wait_until("the session didn't stop at the limit", || !alive(first) && marked(&dir));
    tui.wait_text("Claude limit reached: 50% of the week");
    tui.wait_text("ENG-1's session is stopped until Claude is under your limit again");
    tui.wait_text("Enter starts it anyway");
    tui.wait_text("Claude: 60% (limit 50%, resets in 2d");
    tui.wait_text("☾");
    assert!(tui.text().contains("stub ready for ENG-1"), "{}", tui.text());
    // Selected as it is, it stays down: no new process notes its pid. Its last CLI is gone and
    // the pane has said so, so a start would be under way by now.
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        assert!(pid(&dir) == Some(first) && marked(&dir), "it started unasked:\n{}", tui.text());
        std::thread::sleep(Duration::from_millis(100));
    }

    // Enter is the user asking for it: a new process, which the limit leaves up once it has
    // settled, at a reading of its own over the limit too.
    let seen = looks(&dir);
    tui.send(b"\r");
    tui.wait_until("Enter didn't start the session", || {
        pid(&dir).is_some_and(|p| p != first && alive(p))
    });
    tui.wait_until("it still shows as asleep", || !marked(&dir));
    let second = pid(&dir).unwrap();
    tui.send(b"used 61\r");
    tui.wait_text("Claude: 61% (limit 50%");
    stays_up(&tui, &dir, second, seen, "stopped though the user started it at the limit");
    tui.quit();
}

/// Started with Claude's week already past the user's limit, by the reading its last session
/// saved, taskman starts nothing: not the session in front either, whose pane says it waits,
/// with no CLI run. Enter starts it.
#[test]
fn started_at_the_users_limit_no_session_starts_until_enter() {
    let dir = scratch_dir("statusline-limit-start");
    let mut tui = start("started_at_the_users_limit_a_reading_is_saved", &dir);
    tui.wait_text("stub ready for ENG-1");
    tui.send(b"used 60\r");
    tui.wait_text("Claude: 60%");
    tui.quit();
    std::fs::remove_file(dir.join("ENG-1.pid")).unwrap();

    std::fs::write(dir.join("config.json"), r#"{"claude_limit_percent":50}"#).unwrap();
    let mut tui = start("started_at_the_users_limit_no_session_starts", &dir);
    // Said of a session that never started: one that had would be stopped, not waiting.
    tui.wait_text("ENG-1's session waits until Claude is under your limit again.");
    assert!(pid(&dir).is_none(), "a CLI ran at the limit:\n{}", tui.text());
    tui.wait_text("Claude limit reached: 50% of the week");
    tui.wait_text("Claude: 60% (limit 50%, resets in 2d");
    tui.send(b"\r");
    tui.wait_text("stub ready for ENG-1");
    tui.wait_until("Enter didn't start the session", || pid(&dir).is_some_and(alive));
    tui.quit();
}

/// `secs` since the epoch as a rollout line's time.
fn rollout_time(secs: u64) -> String {
    let out = std::process::Command::new("perl")
        .args(["-MPOSIX", "-e", r#"print strftime("%Y-%m-%dT%H:%M:%S.000Z", gmtime($ARGV[0]))"#])
        .arg(secs.to_string())
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_resumed_codex_sessions_last_reading_shows_before_its_first_turn() {
    let dir = scratch_dir("statusline-codex-resume");
    // The conversation ENG-2 resumes, whose last turn, three hours ago, left Codex's limits.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let folder = dir.join("codex-home/sessions/2026/11/30");
    std::fs::create_dir_all(&folder).unwrap();
    let limits = serde_json::json!({ "timestamp": rollout_time(now - 3 * 3600), "type": "event_msg",
        "payload": { "type": "token_count", "info": null, "rate_limits": { "limit_id": "codex",
            "primary": { "used_percent": 3.0, "window_minutes": 10080, "resets_at": now + 86400 },
            "secondary": null } } });
    std::fs::write(folder.join("rollout-2026-11-30T10-00-00-sid-2.jsonl"), format!("{limits}\n"))
        .unwrap();
    let mut tui =
        start_with("a_resumed_codex_sessions_last_reading_shows", &dir, r#","session_id":"sid-2""#);
    tui.wait_text("stub ready for ENG-1");
    tui.send(b"\x01]");
    tui.wait_text("stub ready for ENG-2");
    // No hook has run: Codex's shows, with its age.
    tui.wait_text("Codex: 3% (3h ago)");
    let shown = footer(&tui);
    assert!(!shown.contains("Claude"), "{shown}");
    // Claude's session has had no response, so with it selected the line says Claude has none.
    tui.send(b"\x01[");
    tui.wait_text("Claude: no reading yet · Codex: 3% (3h ago)");
    tui.quit();
}

/// Limits in the config file that aren't values for them (a percent in quotes, a reset day past
/// what a month has) don't stop taskman from starting: it says which at start and reads them as
/// not set, so the week runs past the 80% that was meant with no limit marked on it.
#[test]
fn limits_in_the_config_file_that_are_not_ones_are_said_at_start() {
    let dir = scratch_dir("statusline-odd-limits");
    let config = r#"{"claude_limit_percent":"80","claude_cap_day":256}"#;
    std::fs::write(dir.join("config.json"), config).unwrap();
    let mut tui = start("limits_in_the_config_file_that_are_not_ones", &dir);
    // The notice first: it shows from the first tick, for a few seconds. One word of it, as a
    // long toast is wrapped between words.
    tui.wait_text("claude_limit_percent");
    tui.wait_text("stub ready for ENG-1");
    tui.send(b"used 90\r");
    tui.wait_text("Claude: 90% (resets in 2d");
    // Neither is in the file's way: it's as it was written until Settings is saved.
    assert_eq!(std::fs::read_to_string(dir.join("config.json")).unwrap(), config);
    tui.quit();
}
