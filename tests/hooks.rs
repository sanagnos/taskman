//! The hooks' status files when a SessionEnd hook fires late: a CLI runs it on the hangup that
//! stops it, after taskman has removed the file. Closed and added again, the ticket doesn't take
//! the old session's end for its own, or resume the old conversation; restarted (`prefix R`), the
//! new session doesn't show as ended. And the settings a session starts with keep its file
//! tools off taskman's own files.

mod common;

use common::{Tui, scratch_dir, script, taskman};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A CLI that reports a conversation of its own through the real hooks, as Claude does: a
/// SessionStart as it starts, with the id it was told to resume or a new one, and a SessionEnd
/// once it has ended. Each is the command its settings name for that event, run through a shell
/// with none of the variables a hook once went by: where a record goes, and which start it's of,
/// is what the command says. The SessionEnd hook is a process of its own, as Claude's is, so it
/// outlives the kill that follows the hangup a moment later when taskman drops a session; it
/// writes once the test lets it (`<KEY>.<PID>.release`, written once the CLI has ended), or gives
/// up when the test has ended and its folder is gone, or after 2 minutes at the least, past any
/// test's limit, as a test that fails keeps its folder. The release names the CLI's pid, so it lets
/// only that CLI's hook write: one for the ticket would let the next CLI's hook write too, on the
/// hangup when taskman quits, and so after the test had removed its folder. The CLI notes its
/// arguments, then its pid, in `dir`.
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
# What writes the end waits from the start, not from a trap on the hangup: taskman kills the CLI
# 200 ms after hanging it up, which on a busy machine came before the trap had forked anything.
# The hangup is ignored before the fork, so it never lacks that, and the double fork leaves it
# out of the CLI's processes, as no work the CLI left running. `$$` is the CLI's pid in it too.
r="$d/$t.$$.release"
trap '' HUP
( (
  i=0; while [ ! -e "$r" ] && [ -d "$d" ] && [ $i -lt 1200 ]; do sleep 0.1; i=$((i + 1)); done
  [ -e "$r" ] || exit 0
  printf '{"hook_event_name":"SessionEnd","reason":"other","session_id":"%s"}' "$sid" | sh -c "$ending"
) & )
trap - HUP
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

/// How a test starts the hook: for which CLI, by its label as `--cli` gives it (none, as for a
/// session a much older taskman started), and how long its process waits once forked, before
/// taskman runs in it: a slow start, which the system has recorded by then; and taskman's command
/// line, `hook done` when `words` is empty.
#[derive(Default, Clone, Copy)]
struct Hook<'a> {
    cli: Option<&'static str>,
    slow_start: Duration,
    words: &'a [&'a str],
}

/// The real command with its real limits, started as `hook` says and given a Stop in the session
/// at `repo`, whose turn began at `head`, with `git` first on PATH. Returns it, its status file
/// and when it was spawned.
fn start_stop(
    dir: &Path,
    repo: &Path,
    head: &str,
    git: &str,
    hook: Hook,
) -> (std::process::Child, PathBuf, Instant) {
    use std::io::Write as _;
    use std::os::unix::process::CommandExt as _;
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
    let mut cmd = taskman(dir);
    let words = if hook.words.is_empty() { &["hook", "done"][..] } else { hook.words };
    // In the scratch folder, where a relative state folder would lead.
    cmd.args(words)
        .current_dir(dir)
        .env("TASKMAN_STATUS_FILE", &status)
        .env("TASKMAN_CWD", repo)
        .env("PATH", path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    if let Some(cli) = hook.cli {
        cmd.env("TASKMAN_CLI", cli);
    }
    if !hook.slow_start.is_zero() {
        let wait = hook.slow_start;
        // SAFETY: the child only sleeps, which is async-signal-safe, before its exec.
        unsafe {
            cmd.pre_exec(move || {
                std::thread::sleep(wait);
                Ok(())
            });
        }
    }
    let spawned = Instant::now();
    let mut child = cmd.spawn().unwrap();
    let stop = r#"{"hook_event_name":"Stop","last_assistant_message":"Done."}"#;
    // A hook that refuses before reading its input has closed the pipe by now.
    let _ = child.stdin.take().unwrap().write_all(stop.as_bytes());
    (child, status, spawned)
}

/// How long a hook took, from just before it was spawned to its end, as a CLI times it, and how
/// much of that went before spawn returned: the fork, which the hook can't count, its exec, which
/// it can, and a slow start.
struct Took {
    all: Duration,
    spawning: Duration,
}

impl std::fmt::Debug for Took {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}, {:?} of it spawning the hook", self.all, self.spawning)
    }
}

/// [`start_stop`], run to its end. Returns the log's text and how long the hook took.
fn stop_with_git(dir: &Path, repo: &Path, head: &str, git: &str, hook: Hook) -> (String, Took) {
    let (mut child, status, spawned) = start_stop(dir, repo, head, git, hook);
    let spawning = spawned.elapsed();
    assert!(child.wait().unwrap().success());
    let took = Took { all: spawned.elapsed(), spawning };
    (std::fs::read_to_string(status.with_extension("events.jsonl")).unwrap(), took)
}

/// A sandbox-off session's hook reads nothing of the sandbox's: with a tickets.json it can't read,
/// its git still runs, as it did before there were sandboxed sessions. A sandboxed session's hook,
/// which runs in its jail, writes only its outbox, as words and numbers: it runs no git, reads no
/// state folder and writes nothing beside the status file the environment names.
#[test]
fn a_sandboxed_hook_writes_only_its_outbox() {
    let dir = scratch_dir("hook-guard");
    let state = dir.join("state/taskman");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("tickets.json"), "not json").unwrap();
    let ran = dir.join("git.ran");
    let git = format!("#!/bin/sh\necho x >> '{}'\nexit 1\n", ran.display());
    let outbox = dir.join("clones/0123456789abcdef/outbox");
    std::fs::create_dir_all(&outbox).unwrap();
    let here = dir.to_str().unwrap();
    let run = |words: &[&str]| {
        let _ = std::fs::remove_file(&ran);
        let hook = Hook { words, ..Hook::default() };
        let (mut child, status, _) = start_stop(&dir, &dir, "abc", &git, hook);
        let code = child.wait().unwrap().code();
        (ran.exists(), code, status)
    };
    let (ran_git, code, status) = run(&["hook", "done"]);
    assert!(ran_git && code == Some(0), "a sandbox-off hook's git didn't run");
    // What the sandbox-off hook left beside the environment's status file, which a sandboxed
    // hook mustn't change: it couldn't write that folder in its jail.
    let beside = || -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(status.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| {
                (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap())
            })
            .filter(|(name, _)| !name.ends_with(".turn.jsonl"))
            .collect();
        files.sort();
        files
    };
    let before = beside();
    let folder = outbox.to_str().unwrap();
    let told = ["--cwd", here, "--repo", here, "--launch", "41-7", "--cli", "Claude"];
    let words: Vec<&str> = ["sandbox-hook", folder, "done"].into_iter().chain(told).collect();
    let (ran_git, code, _) = run(&words);
    assert!(!ran_git && code == Some(0), "{ran_git} {code:?}");
    let read = |name: &str| std::fs::read_to_string(outbox.join(name)).unwrap_or_default();
    assert_eq!((read("state").as_str(), read("stop").as_str()), ("done", "1"));
    let (_, _, _) = run(&words);
    assert_eq!(read("stop"), "2", "each turn's end counts one more");
    assert!(beside() == before, "written beside the environment's status file");
    assert!(!state.join("status").exists(), "written in the state folder");
    // An outbox that isn't a full path, or none at all, fails the hook as a plain error, and
    // runs no git.
    for folder in ["clones/0123456789abcdef/outbox", ""] {
        let (ran_git, code, _) = run(&["sandbox-hook", folder, "done"]);
        assert!(!ran_git && code == Some(1), "{folder:?}: {ran_git} {code:?}");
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
    let (mut child, _, _) = start_stop(&dir, &dir, "abc", &git, Hook::default());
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

/// What Codex gives a hook before it ends it (`CODEX_HOOK_TIMEOUT`).
const HOOK_LIMIT: Duration = Duration::from_secs(3);

/// What Claude Code gives a hook before it ends it, as taskman sets it (`CLAUDE_HOOK_TIMEOUT`).
const CLAUDE_HOOK_LIMIT: Duration = Duration::from_secs(5);

/// A git that ignores being asked to end, as `sleep` inherits the ignored signal.
const STUBBORN_GIT: &str = "#!/bin/sh\ntrap '' TERM\nsleep 60\n";

/// A git that hangs must not cost the turn's line: the CLI ends a hook that takes too long, Codex's
/// at 3 s, so the hook has to be over by then. A session that doesn't say which CLI it runs has its
/// git calls over 1.5 s from the hook's start, as a Codex session does. Sleeping, not working, so a
/// busy machine doesn't change how long this takes by much.
#[test]
fn a_hung_git_still_leaves_the_turns_line() {
    let dir = scratch_dir("hook-hung-git");
    let hung = "#!/bin/sh\nexec sleep 60\n";
    let (log, took) = stop_with_git(&dir, &dir, "abc", hung, Hook::default());
    assert!(log.contains(r#""message":"Done.""#), "{log}");
    assert!(!log.contains("commits") && !log.contains("on_origin"), "{log}");
    assert!(took.all < HOOK_LIMIT, "{took:?}");
}

/// Nor one that doesn't end when it's asked to at its limit, which is given a moment more before
/// it's killed: that moment is within the hook's time too. In a Codex session the hook's calls
/// take all of the 1.5 s from its start (`Cli::stop_git_deadline`), which leaves 1.5 s of the 3
/// for spawning it, writing the line, ending it and a busy machine. On a slow machine, the message
/// says how much went to spawning the hook.
#[test]
fn a_hung_git_that_ignores_being_stopped_still_leaves_the_turns_line() {
    let dir = scratch_dir("hook-stubborn-git");
    let codex = Hook { cli: Some("Codex"), ..Hook::default() };
    let (log, took) = stop_with_git(&dir, &dir, "abc", STUBBORN_GIT, codex);
    assert!(log.contains(r#""message":"Done.""#), "{log}");
    assert!(took.all < HOOK_LIMIT, "{took:?}");
}

/// A hook a busy machine was slow to start has less time for git, not more time in all: the
/// deadline counts from its process's start, which the system recorded before taskman ran in it.
/// Counted from when the hook read the Stop, as it was, this took 3.3 s.
#[test]
fn a_hook_slow_to_start_still_leaves_the_turns_line() {
    let dir = scratch_dir("hook-slow-start");
    let slow =
        Hook { cli: Some("Codex"), slow_start: Duration::from_millis(1200), ..Hook::default() };
    let (log, took) = stop_with_git(&dir, &dir, "abc", STUBBORN_GIT, slow);
    assert!(log.contains(r#""message":"Done.""#), "{log}");
    assert!(took.all < HOOK_LIMIT, "{took:?}");
}

/// Claude Code gives a hook 5 s, so a Claude session's turn's end keeps more time for git than a
/// Codex session's: two calls with the whole 800 ms and their grace each, as before the deadline
/// counted from the hook's start, where a Codex session's are over by 1.5 s. A slow repository's
/// later calls, its log among them, still get time.
#[test]
fn a_claude_sessions_turn_end_gives_git_more_time() {
    let dir = scratch_dir("hook-claude-git");
    let claude = Hook { cli: Some("Claude"), ..Hook::default() };
    let (log, took) = stop_with_git(&dir, &dir, "abc", STUBBORN_GIT, claude);
    assert!(log.contains(r#""message":"Done.""#), "{log}");
    assert!(took.all >= Duration::from_millis(2100), "{took:?}");
    assert!(took.all < CLAUDE_HOOK_LIMIT, "{took:?}");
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
    let (log, _) = stop_with_git(&dir, &repo, start, &stub, Hook::default());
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
        // `taskman remote`'s by name there: the folder may be the user's.
        format!("Edit(/{d}/remote/id_ed25519)"),
        format!("Read(/{d}/remote/id_ed25519)"),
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
        format!("Read(/{c}/remote/**)"),
    ] {
        assert!(deny.contains(&rule), "{rule} isn't in {deny:?}");
    }
    assert!(!deny.iter().any(|r| r.ends_with("config.json)")), "{deny:?}");
    quit(&mut tui);
}
