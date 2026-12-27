//! A closed agent's name used again, as the real binary does it: close Claude `main`, add Codex
//! `main`, close that and resume the Claude one from the Add form's Chat row. Each start is what
//! was asked for, and no chat is lost.

mod common;

use common::{Tui, scratch_dir, script, stubbed};
use std::path::Path;
use std::time::Duration;

const CLAUDE_CHAT: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const CODEX_CHAT: &str = "ffffffff-1111-4222-8333-444444444444";

/// CLI `name`, which reports conversation `sid` as its hooks would (`taskman hook done`), leaves
/// its transcript at `transcript`, and notes its arguments as `start<N>`, one line per start.
fn cli(dir: &Path, name: &str, version: &str, sid: &str, transcript: &str) {
    let text = r#"#!/bin/sh
case "$1" in --version) echo 'VERSION'; exit 0;; --help) exit 0;; esac
mkdir -p "$(dirname 'DIR/TRANSCRIPT')"; echo '{}' > 'DIR/TRANSCRIPT'
echo '{"hook_event_name":"Stop","session_id":"SID"}' | taskman hook done
printf '%s' "NAME $*" | tr '\n' ' ' >> 'DIR/starts'; echo >> 'DIR/starts'
echo "NAME is ready"
exec sleep 300
"#;
    let text = text
        .replace("DIR", &dir.display().to_string())
        .replace("VERSION", version)
        .replace("TRANSCRIPT", transcript)
        .replace("SID", sid)
        .replace("NAME", name);
    script(dir, name, &text);
}

fn state(dir: &Path) -> serde_json::Value {
    let text = std::fs::read_to_string(dir.join("state/taskman/tickets.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The open agent's conversation, and those of the closed ones, as saved.
fn chats(dir: &Path) -> (Option<String>, Vec<String>) {
    let saved = state(dir);
    let sid = |v: &serde_json::Value| v["session_id"].as_str().map(String::from);
    let closed = saved["projects"][0]["closed_agents"].as_array().cloned().unwrap_or_default();
    (sid(&saved["tickets"][0]), closed.iter().filter_map(sid).collect())
}

/// Start `n`'s line, once it's written.
fn start(tui: &Tui, n: usize) -> String {
    let line = || {
        let text = std::fs::read_to_string(tui.dir.join("starts")).unwrap_or_default();
        text.split_inclusive('\n').nth(n).filter(|l| l.ends_with('\n')).map(String::from)
    };
    tui.wait_until(&format!("start {n} not noted"), || line().is_some());
    line().unwrap()
}

/// Closes the open agent, once its session has reported conversation `sid`.
fn close(tui: &mut Tui, sid: &str) {
    let dir = tui.dir.clone();
    tui.wait_until("its conversation isn't saved", || chats(&dir).0.as_deref() == Some(sid));
    tui.send(b"\x01x");
    tui.wait_text("chat is kept: add an agent");
    tui.send(b"\r");
    tui.wait_until("it isn't closed", || chats(&dir).0.is_none());
}

#[test]
fn a_closed_agents_name_starts_new_and_its_chat_can_be_resumed() {
    let dir = scratch_dir("closed-agents");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(dir.join("state/taskman")).unwrap();
    let saved = serde_json::json!({
        "projects": [{"name": "acme", "repo": repo}],
        "tickets": [{"key": "acme-main", "repo": repo, "cwd": repo, "agent": "main"}],
    });
    std::fs::write(dir.join("state/taskman/tickets.json"), saved.to_string()).unwrap();
    let transcript =
        format!("cli-home/sessions/2026/10/30/rollout-2026-10-30T10-00-00-{CODEX_CHAT}.jsonl");
    cli(&dir, "codex", "codex-cli 0.166.0", CODEX_CHAT, &transcript);
    let mut cmd = stubbed(&dir);
    // After `stubbed`, which writes a claude of its own there.
    let transcript = format!("cli-home/projects/acme/{CLAUDE_CHAT}.jsonl");
    cli(&dir, "claude", "2.1.355 (Claude Code)", CLAUDE_CHAT, &transcript);
    cmd.env("TASKMAN_CLAUDE", dir.join("claude"))
        .env("TASKMAN_CODEX", dir.join("codex"))
        .env("CLAUDE_CONFIG_DIR", dir.join("cli-home"))
        .env("CODEX_HOME", dir.join("cli-home"));
    let mut tui = Tui::start("closed-agents", &dir, cmd, Duration::from_secs(90));

    assert!(!start(&tui, 0).contains(CLAUDE_CHAT));
    close(&mut tui, CLAUDE_CHAT);
    assert_eq!(chats(&dir), (None, vec![CLAUDE_CHAT.into()]));

    // Codex main: a new conversation, the Claude one kept.
    tui.send(b"\x01n");
    tui.wait_text("has an old Claude chat");
    tui.send(b"main\t");
    tui.wait_text("Start new");
    // From Chat back up past Name and Role to CLI.
    tui.send(b"\x1b[Z\x1b[Z\x1b[Z");
    tui.send(b"\x1b[C");
    tui.wait_text("‹ Codex ›");
    tui.send(b"\r");
    let codex = start(&tui, 1);
    assert!(codex.starts_with("codex ") && !codex.contains("resume"), "{codex}");
    close(&mut tui, CODEX_CHAT);
    assert_eq!(chats(&dir), (None, vec![CLAUDE_CHAT.into(), CODEX_CHAT.into()]));

    // Back to the first, past the newer Codex one.
    tui.send(b"\x01n");
    tui.wait_text("has 2 old chats");
    tui.send(b"main\t");
    tui.send(b"\x1b[D");
    tui.wait_text("Resume the Claude chat");
    tui.wait_text("‹ Claude ›");
    tui.send(b"\r");
    let claude = start(&tui, 2);
    assert!(claude.starts_with(&format!("claude --resume {CLAUDE_CHAT}")), "{claude}");
    tui.wait_until("the open agent isn't saved", || {
        chats(&dir) == (Some(CLAUDE_CHAT.into()), vec![CODEX_CHAT.into()])
    });
    tui.quit();
}
