//! `taskman send` against the binary, with a stub `codex`: a session messages a Codex ticket that
//! isn't running, which starts with the wake-up as its first prompt, then again while it runs,
//! which goes through `codex queue`; what `codex queue` refuses reaches the sender, and with
//! taskman closed nothing is sent.

mod common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// A `codex` in `dir`. A session notes its arguments (`codex.launch`, one a line), reports its
/// first turn as Codex's hook would when it has a prompt, and waits. `codex queue` notes its own
/// (`codex.queue`) with whether `CLAUDECODE` reached it, or refuses while `codex.refuse` is there.
/// Either way a wake-up it's given is read as the session would: the message's text is copied to
/// `read.<number>` and removed.
fn codex(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
d='DIR'
read_message() {
  id=$(printf '%s' "$1" | sed -n 's/^taskman: message \([0-9]*\) from another agent.*/\1/p')
  [ -n "$id" ] || return 1
  f=$(find "$d/state/taskman/messages" -name "$id.txt")
  cp "$f" "$d/reading" && mv "$d/reading" "$d/read.$id" && rm "$f"
}
for last; do :; done
if [ "$1" = queue ]; then
  [ -e "$d/codex.refuse" ] && { echo "Error: no rollout found for thread" >&2; exit 1; }
  { printf '%s\n' "$@"; echo "nested: $CLAUDECODE"; } >> "$d/codex.queue"
  read_message "$last"
  exit 0
fi
printf '%s\n' "$@" > "$d/codex.launch"
echo "codex ready"
case "$last" in "taskman: message"*)
  start='{"hook_event_name":"UserPromptSubmit","session_id":"sid-codex","prompt":"x"}'
  printf '%s' "$start" | taskman hook working
  read_message "$last"
  printf '%s' '{"hook_event_name":"Stop","session_id":"sid-codex"}' | taskman hook done;;
esac
exec sleep 300
"#;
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

#[test]
fn a_session_messages_a_codex_ticket() {
    let dir = common::scratch_dir("send");
    let repo = common::project(&dir, &["ENG-1", "ENG-2", "ENG-3"]);
    let tickets = dir.join("state/taskman/tickets.json");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&tickets).unwrap()).unwrap();
    saved["tickets"][1]["cli"] = "codex".into();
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
    assert_eq!(file("codex.launch").lines().last(), Some(line));
    assert_eq!(file("read.1"), "the API\nis merged; $(rm -rf /)");
    assert!(!file("codex.launch").contains("API"), "the text is on no command line");
    assert_eq!(file("codex.queue"), "");

    tui.step("running, it's told through its own queue");
    let (ok, said) = send(&dir, &repo, &["2", "and released"]);
    assert!(ok && said.contains("ENG-2 has read message 2"), "{said}");
    let args = file("codex.queue");
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(args[..4], ["queue", "--thread", "sid-codex", "--message"]);
    assert!(args[4].starts_with("taskman: message 2 ") && args[5] == "nested: ", "{args:?}");
    assert_eq!(file("read.2"), "and released");

    tui.step("what codex queue refuses reaches the sender");
    std::fs::write(dir.join("codex.refuse"), "").unwrap();
    let (ok, said) = send(&dir, &repo, &["ENG-2", "hello"]);
    assert!(!ok && said.contains("Codex refused it: Error: no rollout found"), "{said}");

    tui.step("a Claude session, and nothing with taskman closed");
    let (ok, said) = send(&dir, &repo, &["ENG-3", "hello"]);
    assert!(!ok && said.contains("it runs in Claude"), "{said}");
    tui.quit();
    let (ok, said) = send(&dir, &repo, &["ENG-2", "hello"]);
    assert!(!ok && said.contains("taskman isn't running"), "{said}");
}
