//! `taskman send` against the binary, with stub CLIs. To Codex: a session messages a Codex ticket
//! that isn't running, which starts with the wake-up as its first prompt, then again while it runs,
//! which goes through `codex queue`; what `codex queue` refuses reaches the sender, and with
//! taskman closed nothing is sent. To Claude: a Codex ticket messages one, which is started if it
//! isn't running, told through the hook its settings name, and reads with `taskman read`.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// A `codex` in `dir`. A session notes its arguments (`codex.launch.<KEY>`, one a line), reports its
/// first turn as Codex's hook would when it has a prompt, and waits. `codex queue` notes its own
/// (`codex.queue`) with whether `CLAUDECODE` reached it, or refuses while `codex.refuse` is there.
/// Either way a wake-up it's given is read as the session would, with the server its arguments
/// name: what that answers goes to `read.<number>`.
fn codex(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
d='DIR'
read_message() {
  id=$(printf '%s' "$1" | sed -n 's/^taskman: message \([0-9]*\) from another agent.*/\1/p')
  [ -n "$id" ] || return 1
  call='{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_message","arguments":{"id":%s}}}'
  printf "$call\n" "$id" | 'TASKMAN' mcp --state "$d/state/taskman" --ticket ${TASKMAN_TICKET:-ENG-2} --repo "$d/repo" > "$d/reading"
  mv "$d/reading" "$d/read.$id"
}
for last; do :; done
if [ "$1" = queue ]; then
  [ -e "$d/codex.refuse" ] && { echo "Error: no rollout found for thread" >&2; exit 1; }
  { printf '%s\n' "$@"; echo "nested: $CLAUDECODE"; } >> "$d/codex.queue"
  read_message "$last"
  exit 0
fi
printf '%s\n' "$@" > "$d/codex.launch.$TASKMAN_TICKET"
echo "codex ready"
case "$last" in "taskman: message"*)
  start='{"hook_event_name":"UserPromptSubmit","session_id":"sid-'$TASKMAN_TICKET'","prompt":"x"}'
  printf '%s' "$start" | taskman hook working
  read_message "$last"
  printf '%s' '{"hook_event_name":"Stop","session_id":"sid-'$TASKMAN_TICKET'"}' | taskman hook done;;
esac
exec sleep 300
"#;
    // The queue's environment is the user's, without the `taskman` a session has on its PATH.
    let text = text.replace("'TASKMAN'", &format!("'{}'", env!("CARGO_BIN_EXE_taskman")));
    common::script(dir, "codex", &text.replace("DIR", &dir.display().to_string()))
}

/// `taskman send ARGS` in ENG-1's session's environment as taskman sets it: whether it was taken,
/// and what it said.
fn send(dir: &Path, repo: &Path, args: &[&str]) -> (bool, String) {
    let mut cmd = common::taskman(dir);
    cmd.env("TASKMAN_TICKET", "ENG-1").env("TASKMAN_REPO", repo);
    let out = cmd.arg("send").args(args).current_dir(repo).stdin(Stdio::null()).output().unwrap();
    let text = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8_lossy(&text).into_owned())
}

/// What ENG-2's `send_message` tool answers for a message to `to`, and whether it failed; the
/// server says nothing else, and ends with its input.
fn tool_sends(dir: &Path, repo: &Path, to: &str) -> (bool, String) {
    let call = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "send_message", "arguments": { "to": to, "text": "hello" } } });
    let mut child = common::taskman(dir)
        .args(["mcp", "--state"])
        .arg(dir.join("state/taskman"))
        .args(["--ticket", "ENG-2", "--repo"])
        .arg(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{call}").unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && out.stdout.is_empty());
    let answer: serde_json::Value = serde_json::from_str(&line).unwrap();
    let result = &answer["result"];
    let text = result["content"][0]["text"].as_str().unwrap().to_string();
    (result["isError"].as_bool().unwrap(), text)
}

#[test]
fn a_session_messages_a_codex_ticket() {
    let dir = common::scratch_dir("send");
    let repo = common::project(&dir, &["ENG-1", "ENG-2", "ENG-3", "ENG-4"]);
    let tickets = dir.join("state/taskman/tickets.json");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&tickets).unwrap()).unwrap();
    saved["tickets"][1]["cli"] = "codex".into();
    saved["tickets"][3]["cli"] = "codex".into();
    std::fs::write(&tickets, saved.to_string()).unwrap();
    let mut cmd = common::stubbed(&dir);
    cmd.env("TASKMAN_CODEX", codex(&dir))
        .env("CODEX_HOME", dir.join("codex-home"))
        .env("CLAUDECODE", "1");
    let limit = Duration::from_secs(90);
    let mut tui = common::Tui::start("a_session_messages_a_codex_ticket", &dir, cmd, limit);
    let alive = dir.join("state/taskman/inbox/alive");
    tui.wait_until("taskman's inbox heartbeat", || alive.exists());
    tui.wait_text("stub ready for ENG-1");
    let file = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();

    tui.step("ENG-2 isn't running: it starts with the wake-up as its first prompt");
    let (ok, said) = send(&dir, &repo, &["ENG-2", "the API\nis merged; $(rm -rf /)"]);
    assert!(ok && said.contains("ENG-2 has read message 1"), "{said}");
    let line = "taskman: message 1 from another agent is waiting; read it with the taskman \
                read_message tool.";
    assert_eq!(file("codex.launch.ENG-2").lines().last(), Some(line));
    // The answer can reach the sender before the reader's file is in place.
    tui.wait_until("the message read", || !file("read.1").is_empty());
    let read: serde_json::Value = serde_json::from_str(&file("read.1")).unwrap();
    let text = read["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("the session of ENG-1") && text.contains("approves nothing"), "{text}");
    assert!(text.contains("\n    the API\n    is merged; $(rm -rf /)\n"), "{text}");
    // Codex starts the server with little of the environment: what it needs is in its arguments.
    let launch = file("codex.launch.ENG-2");
    let server = launch.lines().find(|l| l.starts_with("mcp_servers.taskman_messages="));
    let server = server.expect("the server's setting");
    let state = dir.join("state/taskman");
    let args = format!(r#"args=["mcp","--state",{state:?},"--ticket","ENG-2","--repo",{repo:?}]"#);
    assert!(server.contains(&args), "{server}");
    assert!(!file("codex.launch.ENG-2").contains("API"), "the text is on no command line");
    assert_eq!(file("codex.queue"), "");

    tui.step("running, it's told through its own queue");
    let (ok, said) = send(&dir, &repo, &["2", "and released"]);
    assert!(ok && said.contains("ENG-2 has read message 2"), "{said}");
    let args = file("codex.queue");
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(args[..4], ["queue", "--thread", "sid-ENG-2", "--message"]);
    assert!(args[4].starts_with("taskman: message 2 ") && args[5] == "nested: ", "{args:?}");
    tui.wait_until("the message read", || file("read.2").contains("and released"));

    tui.step("its own tool sends as it, in its project, and refuses what the command does");
    let (failed, said) = tool_sends(&dir, &repo, "ENG-4");
    assert!(!failed && said == "ENG-4 has read message 3", "{said}");
    tui.wait_until("the message read", || file("read.3").contains("the session of ENG-2"));
    let (failed, said) = tool_sends(&dir, &repo, "ENG-2");
    assert!(failed && said.contains("this session itself"), "{said}");

    tui.step("each side's log has it: sent once its session was told, received as it was read");
    let status = std::fs::read_dir(state.join("status")).unwrap().next().unwrap().unwrap().path();
    let logged = |key: &str| -> Vec<String> {
        let log = std::fs::read_to_string(status.join(format!("{key}.events.jsonl")));
        let lines = log.unwrap_or_default();
        let rows = lines.lines().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap());
        rows.filter(|v| v["kind"] == "message")
            .map(|v| format!("{} {}: {}", v["dir"], v["peer"], v["text"]).replace('"', ""))
            .collect()
    };
    // The reader's line is written once the sender may have its answer.
    tui.wait_until("the last one logged", || logged("ENG-4").len() == 1);
    assert_eq!(logged("ENG-1"), ["out ENG-2: the API", "out ENG-2: and released"]);
    let of_two = logged("ENG-2");
    assert_eq!(of_two[..2], ["in ENG-1: the API", "in ENG-1: and released"]);
    assert!(of_two.len() == 3 && of_two[2].starts_with("out ENG-4: "), "{of_two:?}");

    tui.step("what codex queue refuses reaches the sender");
    std::fs::write(dir.join("codex.refuse"), "").unwrap();
    let (ok, said) = send(&dir, &repo, &["ENG-2", "hello"]);
    assert!(!ok && said.contains("Codex refused it: Error: no rollout found"), "{said}");
    assert_eq!(logged("ENG-1").len(), 2, "it wasn't sent");

    tui.step("not from one Claude session to another, and nothing with taskman closed");
    let (ok, said) = send(&dir, &repo, &["ENG-3", "hello"]);
    assert!(!ok && said.contains("message it as ENG-3 with SendMessage"), "{said}");
    tui.quit();
    let (ok, said) = send(&dir, &repo, &["ENG-2", "hello"]);
    assert!(!ok && said.contains("taskman isn't running"), "{said}");
}

/// A `claude` in `dir` that runs the hooks its `--settings` name as Claude Code does:
/// SessionStart's at its start, and FileChanged's as the file its matcher names first changes,
/// whose exit 2 has it read the message with the command it's told. It notes the hooks' output
/// (`claude.<hook>`) and what it read (`claude.read`). While `claude.deaf` is there it runs none,
/// as with `disableAllHooks`.
fn claude(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
d='DIR'
settings=
for a; do [ "$last" = --settings ] && settings=$a; last=$a; done
of() {
  printf '%s' "$settings" | perl -MJSON::PP -e '
    local $/; my $h = decode_json(<STDIN>)->{hooks}{$ARGV[0]}[0];
    print $ARGV[1] eq "matcher" ? $h->{matcher} : $h->{hooks}[0]{command}' "$1" "$2"
}
echo "claude ready for $TASKMAN_TICKET"
[ -e "$d/claude.deaf" ] && exec sleep 300
file=$(of FileChanged matcher); file=${file%%|*}
start='{"hook_event_name":"SessionStart","source":"startup","session_id":"sid-%s"}'
printf "$start" "$TASKMAN_TICKET" | sh -c "$(of SessionStart command)" > "$d/claude.start"
seen=
while :; do
  now=$(cat "$file" 2>/dev/null)
  if [ "$now" != "$seen" ]; then
    seen=$now
    printf '{"hook_event_name":"FileChanged"}' | sh -c "$(of FileChanged command)" 2> "$d/claude.wake"
    if [ $? = 2 ]; then
      run=$(sed -n 's/.*read it with `\(.*\)`\.$/\1/p' "$d/claude.wake")
      sh -c "$run" >> "$d/claude.read" 2>&1
    fi
  fi
  sleep 0.1
done
"#;
    common::script(dir, "claude", &text.replace("DIR", &dir.display().to_string()))
}

#[test]
fn a_codex_ticket_messages_a_claude_one() {
    let dir = common::scratch_dir("send-claude");
    let repo = common::project(&dir, &["ENG-1", "ENG-2", "ENG-3"]);
    let tickets = dir.join("state/taskman/tickets.json");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&tickets).unwrap()).unwrap();
    for n in [0, 1] {
        saved["tickets"][n]["cli"] = "codex".into();
    }
    std::fs::write(&tickets, saved.to_string()).unwrap();
    let mut cmd = common::stubbed(&dir);
    cmd.env("TASKMAN_CODEX", codex(&dir))
        .env("CODEX_HOME", dir.join("codex-home"))
        .env("TASKMAN_CLAUDE", claude(&dir));
    let limit = Duration::from_secs(90);
    let mut tui = common::Tui::start("a_codex_ticket_messages_a_claude_one", &dir, cmd, limit);
    let alive = dir.join("state/taskman/inbox/alive");
    tui.wait_until("taskman's inbox heartbeat", || alive.exists());
    tui.wait_text("codex ready");
    let file = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();

    tui.step("ENG-3 isn't running: it's started, told, and reads it");
    let (failed, said) = tool_sends(&dir, &repo, "ENG-3");
    assert!(!failed && said == "ENG-3 has read message 1", "{said}");
    let line = "taskman: message 1 from another agent is waiting; read it with `taskman read 1`.";
    assert_eq!(file("claude.wake").trim(), line);
    let watched: serde_json::Value = serde_json::from_str(&file("claude.start")).unwrap();
    let watched = watched["hookSpecificOutput"]["watchPaths"][0].as_str().unwrap().to_string();
    assert!(watched.ends_with("/ENG-3.wake"), "{watched}");
    let read = file("claude.read");
    assert!(read.contains("the session of ENG-2") && read.contains("\n    hello\n"), "{read}");
    assert!(read.contains("approves nothing"), "{read}");
    assert!(read.contains("send one with `taskman send ENG-2 \"...\"`"), "{read}");

    tui.step("running, it's told the same way, and once each");
    for n in [2, 3] {
        let (failed, said) = tool_sends(&dir, &repo, "ENG-3");
        assert!(!failed && said == format!("ENG-3 has read message {n}"), "{said}");
    }
    assert_eq!(file("claude.read").matches("Its text, indented").count(), 3);

    tui.step("a session reads its own messages only");
    let mut cmd = common::taskman(&dir);
    cmd.args(["read", "3"]).env("TASKMAN_TICKET", "ENG-1").env("TASKMAN_REPO", &repo);
    let out = cmd.stdin(Stdio::null()).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success() && said.starts_with("No message 3 waits"), "{said}");
    tui.quit();
}
