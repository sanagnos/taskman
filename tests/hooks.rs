//! The hooks' status files when a SessionEnd hook fires late: a CLI runs it on the hangup that
//! stops it, after taskman has removed the file. Closed and added again, the ticket doesn't take
//! the old session's end for its own, or resume the old conversation; restarted (`prefix R`), the
//! new session doesn't show as ended. And the settings a session starts with keep its file
//! tools off taskman's own files.

mod common;

use common::{Tui, scratch_dir, script, taskman};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A CLI that reports a conversation of its own through the real hooks, as Claude does: a
/// SessionStart as it starts, with the id it was told to resume or a new one, and a SessionEnd on
/// the hangup. Each is the command its settings name for that event, run through a shell with
/// none of the variables a hook once went by: where a record goes, and which start it's of, is
/// what the command says. The SessionEnd hook is a process of its own, as Claude's is, so it
/// outlives the kill that follows the hangup a moment later when taskman drops a session; it
/// writes once the test lets it (`<KEY>.<PID>.release`), or gives up. The release names the CLI's
/// pid, so it lets only that CLI's hook write: one for the ticket would let the next CLI's hook
/// write too, on the hangup when taskman quits, and so after the test had removed its folder. The
/// CLI notes its arguments, then its pid, in `dir`.
fn hooked_cli(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
d='DIR'; t="$TASKMAN_TICKET"
sid="sid-$$"; prev=
for a in "$@"; do [ "$prev" = --resume ] && sid=$a; prev=$a; done
perl -e 'print map { "$_\0" } @ARGV' -- "$@" > "$d/$t.part" && mv "$d/$t.part" "$d/$t.args"
echo $$ > "$d/$t.pid"
named() {
  e=$1; shift
  perl -e 'my $e = shift; my $s = ""; while (@ARGV) { if (shift eq "--settings") { $s = shift; last } } if ($s =~ /"\Q$e\E":.*?"command":"((?:[^"\\]|\\.)*)"/s) { my $c = $1; $c =~ s/\\(.)/$1/g; print $c }' "$e" "$@"
}
started=$(named SessionStart "$@"); ending=$(named SessionEnd "$@")
unset TASKMAN_STATUS_FILE TASKMAN_SESSION_NAME TASKMAN_LAUNCH TASKMAN_CWD TASKMAN_CLI
printf '{"hook_event_name":"SessionStart","source":"startup","session_id":"%s"}' "$sid" | sh -c "$started"
ended() {
  # Ignored before the fork, so the hook inherits that: the shell exits at once, and the hangup
  # that sends to its process group would end a child that hadn't set it yet.
  trap '' HUP
  (
    r="$d/$t.$$.release"
    i=0; while [ ! -e "$r" ] && [ $i -lt 300 ]; do sleep 0.05; i=$((i + 1)); done
    [ -e "$r" ] || exit 0
    printf '{"hook_event_name":"SessionEnd","reason":"other","session_id":"%s"}' "$sid" | sh -c "$ending"
  ) &
  exit 0
}
trap ended HUP
echo "stub ready for $t"
while :; do sleep 0.1; done
"#;
    script(dir, "claude", &text.replace("DIR", &dir.display().to_string()))
}

/// Project acme with tickets ENG-1 and ENG-2 in `dir`, ENG-1 selected, run by `hooked_cli`.
/// Returns the repo.
fn start(name: &'static str, dir: &Path) -> (PathBuf, Tui) {
    let repo = common::project(dir, &["ENG-1", "ENG-2"]);
    let mut cmd = taskman(dir);
    cmd.env("TASKMAN_CLAUDE", hooked_cli(dir)).env("CLAUDE_CONFIG_DIR", dir.join("claude-config"));
    let tui = Tui::start(name, dir, cmd, Duration::from_secs(90));
    (repo, tui)
}

/// The pid of the CLI last started for `key`.
fn pid(dir: &Path, key: &str) -> Option<i32> {
    std::fs::read_to_string(dir.join(format!("{key}.pid"))).ok()?.trim().parse().ok()
}

/// Whether `pid` runs. A zombie doesn't: signal 0 finds one until its parent reaps it, and a
/// process whose parent ended waits for whatever adopts it to, which a container may never do.
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks the process exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // `ps -o stat=` on Linux and macOS alike: Z for a zombie. A `ps` that can't run or doesn't
    // answer (one that takes neither option, or the process gone since) leaves signal 0's answer
    // standing, so a test can't pass for want of one; a process that did end is seen at the next
    // look.
    let ps =
        std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output();
    match ps {
        Ok(o) if o.status.success() => {
            let stat = String::from_utf8_lossy(&o.stdout);
            !stat.trim_start().starts_with('Z')
        }
        _ => true,
    }
}

/// What the CLI last started for `key` was started with.
fn args(dir: &Path, key: &str) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join(format!("{key}.args"))).unwrap_or_default();
    text.split_terminator('\0').map(str::to_string).collect()
}

/// The conversation tickets.json records for `key`.
fn saved_sid(dir: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("state/taskman/tickets.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let t = v["tickets"].as_array()?.iter().find(|t| t["key"] == key)?;
    t["session_id"].as_str().map(str::to_string)
}

/// `key`'s status file as the hooks last wrote it.
fn status(dir: &Path, key: &str) -> String {
    let folders = std::fs::read_dir(dir.join("state/taskman/status")).into_iter().flatten();
    folders
        .flatten()
        .find_map(|d| std::fs::read_to_string(d.path().join(format!("{key}.json"))).ok())
        .unwrap_or_default()
}

/// Leaves a transcript for conversation `sid`, so the CLI would resume it.
fn transcript(dir: &Path, sid: &str) {
    let folder = dir.join("claude-config/projects/acme");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(format!("{sid}.jsonl")), "{}\n").unwrap();
}

/// `key`'s row of the sidebar, which is 30 columns wide on the test terminal.
fn sidebar_row(tui: &Tui, key: &str) -> String {
    let text = tui.text();
    let mut rows = text.lines().map(|l| l.chars().take(30).collect::<String>());
    rows.find(|r| r.contains(key)).unwrap_or_default()
}

/// Lets the SessionEnd hook of `key`'s old CLI, `old`, write, and gives the TUI time to have read
/// it: it reads status files every 300 ms, and what it mustn't do with this one shows nowhere.
fn let_end(tui: &Tui, dir: &Path, key: &str, old: i32) {
    tui.wait_until("the old CLI didn't end", || !alive(old));
    std::fs::write(dir.join(format!("{key}.{old}.release")), "").unwrap();
    tui.wait_until("the old session's end wasn't written", || {
        status(dir, key).contains("\"ended\"")
    });
    std::thread::sleep(Duration::from_millis(1000));
}

fn quit(tui: &mut Tui) {
    tui.send(b"\x01q");
    tui.wait_text("Quit taskman?");
    tui.send(b"\r");
    assert!(tui.wait_exit().success());
}

#[test]
fn a_closed_tickets_late_session_end_is_not_the_reopened_tickets() {
    let dir = scratch_dir("hooks-close");
    let (repo, mut tui) = start("hooks-close", &dir);
    tui.wait_text("stub ready for ENG-1");
    let old = pid(&dir, "ENG-1").unwrap();
    let old_sid = format!("sid-{old}");
    tui.wait_until("ENG-1's conversation wasn't saved", || {
        saved_sid(&dir, "ENG-1").as_deref() == Some(old_sid.as_str())
    });
    transcript(&dir, &old_sid);
    // ENG-2 selected, so ENG-1 isn't when it comes back.
    tui.send(b"\x01]");
    tui.wait_text("stub ready for ENG-2");

    // Closed and added again from a shell, as an agent would do it, before the old CLI's
    // SessionEnd hook runs.
    let run = |args: &[&str]| {
        let out = taskman(&dir).args(args).current_dir(&repo).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    run(&["close", "ENG-1"]);
    run(&["add", "ENG-1"]);
    tui.wait_until("ENG-1 wasn't added again", || sidebar_row(&tui, "ENG-1").contains("new"));
    let_end(&tui, &dir, "ENG-1", old);
    let row = sidebar_row(&tui, "ENG-1");
    assert!(row.contains("new") && !row.contains('■'), "{row}");
    assert_eq!(saved_sid(&dir, "ENG-1"), None, "the old conversation became the new ticket's");

    // Selected, it starts a conversation of its own.
    tui.send(b"\x01]");
    tui.wait_until("ENG-1 didn't start", || pid(&dir, "ENG-1").is_some_and(|p| p != old));
    let new = pid(&dir, "ENG-1").unwrap();
    assert!(!args(&dir, "ENG-1").iter().any(|a| a == "--resume"), "{:?}", args(&dir, "ENG-1"));
    tui.wait_until("the new conversation wasn't saved", || {
        saved_sid(&dir, "ENG-1").as_deref() == Some(format!("sid-{new}").as_str())
    });
    quit(&mut tui);
}

#[test]
fn a_restarted_sessions_late_end_does_not_show_the_new_one_as_ended() {
    let dir = scratch_dir("hooks-restart");
    let (_repo, mut tui) = start("hooks-restart", &dir);
    tui.wait_text("stub ready for ENG-1");
    let old = pid(&dir, "ENG-1").unwrap();
    let sid = format!("sid-{old}");
    tui.wait_until("ENG-1's conversation wasn't saved", || {
        saved_sid(&dir, "ENG-1").as_deref() == Some(sid.as_str())
    });
    transcript(&dir, &sid);

    // Restarted: the new CLI resumes the same conversation, so the old one's end names it too.
    tui.send(b"\x01R");
    tui.wait_until("ENG-1 didn't restart", || pid(&dir, "ENG-1").is_some_and(|p| p != old));
    assert_eq!(args(&dir, "ENG-1")[..2], ["--resume".to_string(), sid.clone()]);
    tui.wait_text("stub ready for ENG-1");
    // The second start this taskman made: its pid, when it made its first, and the count.
    let ours = format!("{}-", tui.child.id());
    let second_start = |record: &str| {
        let record: serde_json::Value = serde_json::from_str(record).unwrap_or_default();
        record["launch"].as_str().is_some_and(|l| l.starts_with(&ours) && l.ends_with("-2"))
    };
    tui.wait_until("the new start didn't report", || second_start(&status(&dir, "ENG-1")));
    let_end(&tui, &dir, "ENG-1", old);
    let row = sidebar_row(&tui, "ENG-1");
    assert!(row.contains('○') && !row.contains('■'), "the new session shows as ended: {row}");
    assert!(tui.text().contains("stub ready for ENG-1"), "{}", tui.text());
    quit(&mut tui);
}

/// The real command, given a hook's input as a CLI gives it: a message from another session and a
/// send each write a line beside the status file, and a Codex prompt writes none.
#[test]
fn the_hook_logs_messages_from_recorded_input() {
    use std::io::Write as _;
    use std::process::Stdio;
    let dir = scratch_dir("hook-log-messages");
    let status = dir.join("status/acme/ENG-52.json");
    let log = status.with_extension("events.jsonl");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks");
    let feed = |file: &str, state: &str| {
        let input = std::fs::read(fixtures.join(file)).unwrap();
        let mut child = taskman(&dir)
            .args(["hook", state])
            .env("TASKMAN_STATUS_FILE", &status)
            .env("TASKMAN_CWD", &dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&input).unwrap();
        assert!(child.wait().unwrap().success());
    };
    feed("codex-user-prompt.json", "working");
    feed("codex-bash.json", "working");
    assert!(!log.exists(), "nothing to log yet");
    feed("claude-received.json", "working");
    feed("claude-send.json", "working");
    feed("claude-send-failed.json", "working");
    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].contains(r#""dir":"in""#) && lines[0].contains("Fix the lint failure."));
    assert!(lines[1].contains(r#""dir":"out""#) && lines[1].contains("Rebase on main"));
    assert!(!text.contains("Then push") && !text.contains("The base is about to go"), "{text}");
}

/// A prompt that merely starts as a message, in a session taskman says runs Codex, stays out of the
/// log: the user's own prompts aren't logged.
#[test]
fn a_codex_session_logs_no_message() {
    use std::io::Write as _;
    use std::process::Stdio;
    let dir = scratch_dir("hook-codex-no-message");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks");
    let input = std::fs::read(fixtures.join("claude-received.json")).unwrap();
    let logged = |cli: &str| {
        let status = dir.join(format!("status/acme/{cli}.json"));
        let mut child = taskman(&dir)
            .args(["hook", "working"])
            .env("TASKMAN_STATUS_FILE", &status)
            .env("TASKMAN_CWD", &dir)
            .env("TASKMAN_CLI", cli)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&input).unwrap();
        assert!(child.wait().unwrap().success());
        status.with_extension("events.jsonl").exists()
    };
    assert!(!logged("Codex"));
    assert!(logged("Claude"));
}

/// The real command, told of its session on its command line as a session's settings have it,
/// with variables that say otherwise in every one: it goes by its command line alone.
#[test]
fn the_hook_goes_by_its_command_line_not_its_environment() {
    use std::io::Write as _;
    use std::process::Stdio;
    let dir = scratch_dir("hook-told");
    let status = dir.join("status/acme/ENG-52.json");
    let other = dir.join("elsewhere/ENG-52.json");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    let mut child = taskman(&dir)
        .args(["hook", "done", "--status"])
        .arg(&status)
        .arg("--cwd")
        .arg(&dir)
        .arg("--repo")
        .arg(&dir)
        .args(["--name", "ENG-52", "--launch", "41-7", "--cli", "Claude", "--later", "x"])
        .env("TASKMAN_STATUS_FILE", &other)
        .env("TASKMAN_CWD", dir.join("elsewhere"))
        .env("TASKMAN_REPO", dir.join("elsewhere"))
        .env("TASKMAN_SESSION_NAME", "another")
        .env("TASKMAN_LAUNCH", "9-9")
        .env("TASKMAN_CLI", "Codex")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let stop = r#"{"hook_event_name":"Stop","last_assistant_message":"Done."}"#;
    child.stdin.take().unwrap().write_all(stop.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
    let record = std::fs::read_to_string(&status).unwrap();
    assert!(record.contains(r#""name":"ENG-52""#), "{record}");
    assert!(record.contains(r#""launch":"41-7""#), "{record}");
    let log = std::fs::read_to_string(status.with_extension("events.jsonl")).unwrap();
    assert!(log.contains(r#""message":"Done.""#), "{log}");
    // Nothing went where the variables point.
    let left: Vec<_> = std::fs::read_dir(other.parent().unwrap()).unwrap().flatten().collect();
    assert!(left.is_empty(), "{left:?}");
}

/// The real command at the end of a turn whose CLI still runs tasks in the background, given
/// input recorded from Claude Code: its record says how many, and so does every record until the
/// next turn's end, in the order a background subagent was seen to give (its own tool calls run
/// the session's hooks, then the reminder that the session waits for input, then the prompt that
/// hands its result back). The end of a turn that left none says nothing of them, nor does
/// another start of the CLI, nor a Codex session's record, whatever its input holds.
#[test]
fn a_turns_end_records_the_tasks_its_cli_still_runs() {
    use std::io::Write as _;
    use std::process::Stdio;
    let dir = scratch_dir("hook-background");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks");
    let feed_from = |launch: &str, cli: &str, state: &str, input: &[u8]| {
        let status = dir.join(format!("status/acme/{cli}.json"));
        let mut child = taskman(&dir)
            .args(["hook", state, "--status"])
            .arg(&status)
            .arg("--cwd")
            .arg(&dir)
            .arg("--repo")
            .arg(&dir)
            .args(["--name", "ENG-52", "--launch", launch, "--cli", cli])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        assert!(child.wait().unwrap().success());
        std::fs::read_to_string(&status).unwrap()
    };
    let feed = |cli: &str, state: &str, input: &[u8]| feed_from("41-7", cli, state, input);
    let noted = |record: &str| record.contains(r#""background":"#);
    let says = |record: &str, state: &str| {
        record.starts_with(r#"{"background":1,"#)
            && record.contains(&format!(r#""state":"{state}""#))
    };
    let listed = std::fs::read(fixtures.join("claude-stop-background.json")).unwrap();
    let record = feed("Claude", "done", &listed);
    assert!(says(&record, "done"), "{record}");
    // The subagent's own tool call, which isn't a turn: the session stays done.
    let tool = std::fs::read(fixtures.join("claude-subagent-pre-tool.json")).unwrap();
    let record = feed("Claude", "working", &tool);
    assert!(says(&record, "done"), "{record}");
    let waits = br#"{"hook_event_name":"Notification","notification_type":"idle_prompt","message":"Claude is waiting for your input"}"#;
    let record = feed("Claude", "needs", waits);
    assert!(says(&record, "done"), "{record}");
    let prompt = std::fs::read(fixtures.join("claude-user-prompt.json")).unwrap();
    let record = feed("Claude", "working", &prompt);
    assert!(says(&record, "working"), "{record}");
    let none = std::fs::read(fixtures.join("claude-stop.json")).unwrap();
    let record = feed("Claude", "done", &none);
    assert!(!noted(&record) && record.contains(r#""state":"done""#), "{record}");
    // The CLI's next start has none of the last one's tasks.
    feed("Claude", "done", &listed);
    let record = feed_from("41-8", "Claude", "working", &prompt);
    assert!(!noted(&record) && record.contains(r#""state":"working""#), "{record}");
    let record = feed("Codex", "done", &listed);
    assert!(!noted(&record) && record.contains(r#""state":"done""#), "{record}");
}

/// The real command with its real limits, started and given a Stop in the session at `repo`, whose
/// turn began at `head`, with `git` first on PATH. Returns it and its status file.
fn start_stop(dir: &Path, repo: &Path, head: &str, git: &str) -> (std::process::Child, PathBuf) {
    start_hook(dir, repo, head, git, &["hook", "done"])
}

/// [`start_stop`], with `words` for taskman's command line.
fn start_hook(
    dir: &Path,
    repo: &Path,
    head: &str,
    git: &str,
    words: &[&str],
) -> (std::process::Child, PathBuf) {
    use std::io::Write as _;
    use std::process::Stdio;
    let bin = dir.join("git-stub");
    std::fs::create_dir_all(&bin).unwrap();
    script(&bin, "git", git);
    let status = dir.join("status/acme/ENG-52.json");
    std::fs::create_dir_all(status.parent().unwrap()).unwrap();
    // The hook runs git only where there's a repository to name to it.
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let begun = format!("{{\"head\":\"{head}\",\"ts\":1}}\n");
    std::fs::write(status.with_extension("turn.jsonl"), begun).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    // In the scratch folder, where a relative state folder would lead.
    let mut child = taskman(dir)
        .args(words)
        .current_dir(dir)
        .env("TASKMAN_STATUS_FILE", &status)
        .env("TASKMAN_CWD", repo)
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let stop = r#"{"hook_event_name":"Stop","last_assistant_message":"Done."}"#;
    // A hook that refuses before reading its input has closed the pipe by now.
    let _ = child.stdin.take().unwrap().write_all(stop.as_bytes());
    (child, status)
}

/// [`start_stop`], run to its end. Returns the log's text and how long the hook took.
fn stop_with_git(dir: &Path, repo: &Path, head: &str, git: &str) -> (String, Duration) {
    let started = std::time::Instant::now();
    let (mut child, status) = start_stop(dir, repo, head, git);
    assert!(child.wait().unwrap().success());
    let took = started.elapsed();
    (std::fs::read_to_string(status.with_extension("events.jsonl")).unwrap(), took)
}

/// A sandbox-off session's hook reads nothing of the sandbox's: with a tickets.json it can't read,
/// its git still runs, as it did before there were sandboxed sessions. A sandboxed session's hook
/// goes by the state folder its command line names, never the environment's: its git runs only
/// once that's read.
#[test]
fn only_a_sandboxed_hook_goes_by_the_saved_clones() {
    let dir = scratch_dir("hook-guard");
    let state = dir.join("state/taskman");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("tickets.json"), "not json").unwrap();
    let ran = dir.join("git.ran");
    let git = format!("#!/bin/sh\necho x >> '{}'\nexit 1\n", ran.display());
    let status = dir.join("status/acme/ENG-52.json");
    let (status, here) = (status.to_str().unwrap(), dir.to_str().unwrap());
    // A sandboxed hook goes by its command line alone: what follows the state, as the TUI writes.
    let told = ["--status", status, "--cwd", here, "--repo", here];
    let run_with = |words: &[&str], told: &[&str]| {
        let _ = std::fs::remove_file(&ran);
        let words: Vec<&str> = words.iter().chain(told).copied().collect();
        let (mut child, _) = start_hook(&dir, &dir, "abc", &git, &words);
        let code = child.wait().unwrap().code();
        (ran.exists(), code)
    };
    let run = |words: &[&str]| {
        let told: &[&str] = if words[0] == "hook" { &[] } else { &told };
        let (ran, code) = run_with(words, told);
        assert_eq!(code, Some(0), "{words:?}");
        ran
    };
    assert!(run(&["hook", "done"]), "a sandbox-off hook's git didn't run");
    let folder = state.to_str().unwrap();
    assert!(!run(&["sandbox-hook", folder, "done"]), "a sandboxed hook ran git unguarded");
    // The command line's folder and the environment's hold different states, so a hook that read
    // the environment's would do otherwise: none in the one named, and the environment's fine.
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let named = elsewhere.to_str().unwrap();
    std::fs::write(state.join("tickets.json"), "{}").unwrap();
    assert!(!run(&["sandbox-hook", named, "done"]), "the environment's state folder was read");
    // The one named fine, and the environment's not.
    std::fs::write(elsewhere.join("tickets.json"), "{}").unwrap();
    std::fs::write(state.join("tickets.json"), "not json").unwrap();
    assert!(run(&["sandbox-hook", named, "done"]), "the named state folder wasn't read");
    // Its git runs only with both folders on its command line, never the environment's or the
    // input's (`TASKMAN_CWD` names one here).
    let (ran, code) = run_with(&["sandbox-hook", named, "done"], &told[..4]);
    assert!(!ran && code == Some(0), "git ran with no --repo");
    let (ran, code) = run_with(&["sandbox-hook", named, "done"], &[]);
    assert!(!ran && code == Some(0), "git ran with what the environment said");
    // A folder that isn't a full path, or none at all, fails the hook as a plain error, whatever
    // the environment's says, and runs no git.
    std::fs::write(state.join("tickets.json"), "{}").unwrap();
    for folder in ["state/taskman", ""] {
        let (ran, code) = run_with(&["sandbox-hook", folder, "done"], &told);
        assert!(!ran && code == Some(1), "{folder:?}: {ran} {code:?}");
    }
}

/// A hook the CLI ends with SIGTERM, as Claude Code does one past its limit, stops the git it was
/// waiting for: git runs in a session of its own, which a signal to the hook's group doesn't
/// reach, so it would run on. (Codex kills the hook outright, which nothing can catch.)
#[test]
fn a_hook_ended_by_sigterm_stops_its_git() {
    let dir = scratch_dir("hook-sigterm");
    let pids = dir.join("git.pids");
    let git = format!("#!/bin/sh\necho $$ >> '{}'\nexec sleep 60\n", pids.display());
    let (mut child, _) = start_stop(&dir, &dir, "abc", &git);
    // Its pid written, not only the file made: the shell makes the file before `echo` writes to
    // it, and a git stopped in between (as the hook does on the signal) leaves it empty.
    let written = || std::fs::read_to_string(&pids).is_ok_and(|p| p.ends_with('\n'));
    assert!(common::wait_until(written), "git never started");
    // SAFETY: kill only sends the signal, to the hook this test started and hasn't reaped.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGTERM) };
    let ended = child.wait().unwrap();
    assert!(!ended.success(), "the hook went on to the end: {ended:?}");
    // Each git the hook started, the one it was waiting for when the signal came included.
    let started: Vec<i32> = std::fs::read_to_string(&pids)
        .unwrap()
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .collect();
    assert!(!started.is_empty(), "no pid in {}", pids.display());
    assert!(common::wait_until(|| !started.iter().any(|&p| alive(p))), "git runs on: {started:?}");
}

/// What Claude Code gives a hook before it ends it; Codex gives 3 s (`CODEX_HOOK_TIMEOUT`).
const CLAUDE_LIMIT: Duration = Duration::from_secs(5);

/// What the hook gives its git calls (`hook::RELEASE_STOP_WAIT`), which holds the moment one that
/// won't stop is given before it's killed (`proc::STOP_GRACE`, taken off each call's limit), and
/// 0.3 s for reaping the last call, writing the turn's line and ending (the stubs start inside the
/// calls' limits, or before the first's mark): from its first git's start to its own end the hook
/// must fit in this. Timed from there because what comes before, starting a debug binary on a
/// busy machine, is no part of what's tested, and a release binary starts in a fraction of it.
/// That the whole hook fits in Codex's 3 s rests on the unit test of the hook's limits
/// (`hook::tests`); here the whole run is held to Claude Code's.
const GIT_BUDGET: Duration = Duration::from_millis(2300 + 300);

/// The Stop hook with a git that hangs as `body` says: its turn's log, how long the whole hook
/// took, and how long it took from its first git's start, which the stub marks by making a file.
/// Both on the monotonic clock: the wall clock, and so a file's time, can step while the hook runs
/// (WSL's was seen jumping 0.8 s forward as it synced with the host's).
fn stop_with_hung_git(name: &str, body: &str) -> (String, Duration, Duration) {
    use std::time::Instant;
    let dir = scratch_dir(name);
    let first = dir.join("git.first");
    let git = format!("#!/bin/sh\n[ -e '{0}' ] || : > '{0}'\n{body}", first.display());
    let marked = first.clone();
    let seen = std::thread::spawn(move || {
        let give_up = Instant::now() + Duration::from_secs(10);
        while !marked.exists() && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(2));
        }
        marked.exists().then(Instant::now)
    });
    let (log, took) = stop_with_git(&dir, &dir, "abc", &git);
    let ended = Instant::now();
    let began = seen.join().unwrap().expect("git never ran");
    (log, took, ended.duration_since(began))
}

/// A git that hangs must not cost the turn's line: the CLI ends a hook that takes too long, so the
/// hook's part from its first git is held to its budget (`GIT_BUDGET`), and the whole run to Claude
/// Code's limit. Sleeping, not working, so a busy machine doesn't change how long this takes by
/// much.
#[test]
fn a_hung_git_still_leaves_the_turns_line() {
    let (log, took, from_git) = stop_with_hung_git("hook-hung-git", "exec sleep 60\n");
    eprintln!("hung git: {from_git:?} of {GIT_BUDGET:?} from its first git, {took:?} in all");
    assert!(log.contains(r#""message":"Done.""#), "{log}");
    assert!(!log.contains("commits") && !log.contains("on_origin"), "{log}");
    assert!(from_git < GIT_BUDGET, "{from_git:?}");
    assert!(took < CLAUDE_LIMIT, "{took:?}");
}

/// Nor one that doesn't end when it's asked to at its limit, which is given a moment more before
/// it's killed: that moment is within the hook's budget too. The hook's two calls take about 2.1 s
/// of their 2.3 here (`STOP_WAIT`; the third has no time left to run in).
#[test]
fn a_hung_git_that_ignores_being_stopped_still_leaves_the_turns_line() {
    let (log, took, from_git) = stop_with_hung_git("hook-stubborn-git", "trap '' TERM\nsleep 60\n");
    eprintln!("stubborn git: {from_git:?} of {GIT_BUDGET:?} from its first git, {took:?} in all");
    assert!(log.contains(r#""message":"Done.""#), "{log}");
    assert!(from_git < GIT_BUDGET, "{from_git:?}");
    assert!(took < CLAUDE_LIMIT, "{took:?}");
}

/// A log too slow to answer isn't a default branch that's gone: asking again without leaving it out
/// would count what a rebase brought in as the turn's.
#[test]
fn a_slow_log_doesnt_claim_the_default_branchs_commits() {
    let dir = scratch_dir("hook-slow-log");
    let repo = dir.join("acme");
    std::fs::create_dir_all(&repo).unwrap();
    common::sh(
        &repo,
        "git init -q -b main && git commit -q --allow-empty -m start \
         && git rev-parse HEAD > ../start && git checkout -q -b eng-52 \
         && git checkout -q main && git commit -q --allow-empty -m upstream \
         && git checkout -q eng-52 && git rebase -q main",
    );
    let start = std::fs::read_to_string(dir.join("start")).unwrap();
    let start = start.trim();
    let path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|d| d.join("git"))
        .find(|g| g.exists())
        .unwrap();
    // Hangs on the log that leaves the default branch out, and is itself for all the rest.
    let stub = format!(
        "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in ^*) exec sleep 60;; esac; done\n\
         exec '{}' \"$@\"\n",
        path.display()
    );
    let (log, _) = stop_with_git(&dir, &repo, start, &stub);
    assert!(log.contains(r#""message":"Done.""#), "{log}");
    assert!(!log.contains("commits"), "the rebase's commit isn't the turn's: {log}");
}

/// The deny rules in the `--settings` the CLI last started for ENG-1 got.
fn deny_rules(dir: &Path) -> Vec<String> {
    let args = args(dir, "ENG-1");
    let at = args.iter().position(|a| a == "--settings").expect("no --settings");
    let settings: serde_json::Value = serde_json::from_str(&args[at + 1]).unwrap();
    let deny = settings["permissions"]["deny"].as_array().unwrap();
    deny.iter().map(|r| r.as_str().unwrap().to_string()).collect()
}

/// The settings a session starts with keep its file tools off taskman's own files, where the
/// test's environment put them: no edits to the state folder, the config file or the tokens
/// folder beside it, and no reads of the tokens. Claude takes `//` as the root.
#[test]
fn a_sessions_file_tools_keep_off_taskmans_files() {
    let dir = scratch_dir("hooks-guarded");
    let (_repo, mut tui) = start("hooks-guarded", &dir);
    tui.wait_text("stub ready for ENG-1");
    let deny = deny_rules(&dir);
    let d = dir.display();
    for rule in [
        format!("Edit(/{d}/state/taskman/**)"),
        format!("Edit(/{d}/config.json)"),
        format!("Edit(/{d}/tokens/**)"),
        format!("Read(/{d}/tokens/**)"),
    ] {
        assert!(deny.contains(&rule), "{rule} isn't in {deny:?}");
    }
    quit(&mut tui);
}

/// Without `TASKMAN_CONFIG`, the whole config folder `XDG_CONFIG_HOME` gives is taskman's, so
/// nothing under it may be edited, and its tokens not read.
#[test]
fn a_sessions_file_tools_keep_off_taskmans_config_folder() {
    let dir = scratch_dir("hooks-guarded-folder");
    common::project(&dir, &["ENG-1"]);
    let mut cmd = taskman(&dir);
    cmd.env_remove("TASKMAN_CONFIG")
        .env("TASKMAN_CLAUDE", hooked_cli(&dir))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"));
    let mut tui = Tui::start("hooks-guarded-folder", &dir, cmd, Duration::from_secs(90));
    tui.wait_text("stub ready for ENG-1");
    let deny = deny_rules(&dir);
    let config = dir.join("home/.config/taskman");
    let c = config.display();
    for rule in [
        format!("Edit(/{}/state/taskman/**)", dir.display()),
        format!("Edit(/{c}/**)"),
        format!("Read(/{c}/tokens/**)"),
    ] {
        assert!(deny.contains(&rule), "{rule} isn't in {deny:?}");
    }
    assert!(!deny.iter().any(|r| r.ends_with("config.json)")), "{deny:?}");
    quit(&mut tui);
}
