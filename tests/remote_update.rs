//! `taskman remote update` through the real binary, with `common::remote`'s stand-ins for the
//! service and ssh, and a box whose taskman and systemctl are stubs keeping their state in files:
//! what's installed and restarted, what's asked first, and what's said when either fails. On Linux
//! only, as a box is: the running taskman is told by its name in /proc.
#![cfg(target_os = "linux")]

mod common;

use common::remote::{logged_in, remote};
use common::script;
use std::io::Write;
use std::path::PathBuf;

/// The box's taskman. `serve` stands in for the one that runs, until `serving` goes.
const TASKMAN: &str = r#"#!/bin/sh
d=$(cd "$(dirname "$0")" && pwd)
state=$HOME/.local/state/taskman/inbox
drop() { kill "$(tail -n 1 "$d/../../bin/ssh.pids")"; }
case "$*" in
  --version) echo "taskman $(cat "$d/installed")" ;;
  update)
    echo update >>"$d/calls"
    if [ -e "$d/update-fails" ]; then cat "$d/update-fails" >&2; exit 1; fi
    if [ -e "$d/update-drops" ]; then rm "$d/update-drops"; drop; fi
    cp "$d/release" "$d/installed"
    printf 'Checked against its checksum alone: no gh\033[2J here%0400d.\n' 0
    echo "Restart taskman to use it: quit with ctrl+a q, then run taskman again." ;;
  "status --all-projects --json") cat "$d/status"; exit 1 ;;
  "service status") echo "stopped: it failed (exit-code)"; exit 3 ;;
  serve)
    mkdir -p "$state"; touch "$d/serving"
    echo "{\"version\":\"$(cat "$d/installed")\",\"inbox\":9,\"lock\":true,\"pid\":$$}" >"$state/alive"
    while [ -e "$d/serving" ]; do sleep 0.02; done
    rm -f "$state/alive"; rm "$d/serves" ;;
  *) exit 2 ;;
esac
"#;

const SYSTEMCTL: &str = r#"#!/bin/sh
d=$(cd "$(dirname "$0")" && pwd)
case "$*" in
  "--user show taskman.service -p ActiveState") echo "ActiveState=$(cat "$d/active")"; exit ;;
esac
echo "$*" >>"$d/calls"
case "$*" in
  "--user reset-failed taskman.service") ;;
  "--user try-restart taskman.service")
    if [ -e "$d/restart-refused" ]; then echo "Access denied" >&2; exit 1; fi
    rm "$d/serving"; while [ -e "$d/serves" ]; do sleep 0.02; done
    if [ -e "$d/stays-down" ]; then echo failed >"$d/active"; exit 0; fi
    "$d/start"
    if [ -e "$d/restart-drops" ]; then kill "$(tail -n 1 "$d/../../bin/ssh.pids")"; fi ;;
  *) exit 1 ;;
esac
"#;

/// Starts the box's taskman and waits for it to say so.
const START: &str = r#"#!/bin/sh
d=$(cd "$(dirname "$0")" && pwd)
touch "$d/serves"
"$d/taskman" serve </dev/null >/dev/null 2>&1 &
until [ -s "$HOME/.local/state/taskman/inbox/alive" ]; do sleep 0.02; done
"#;

const RESTARTED: [&str; 2] =
    ["--user reset-failed taskman.service", "--user try-restart taskman.service"];

/// A box whose service runs taskman `running`, with `installed` there and `latest` released.
/// Stopped when dropped.
struct Box {
    bin: PathBuf,
    dir: common::Scratch,
}

impl Box {
    fn new(name: &str, running: &str, installed: &str, latest: &str) -> Self {
        let dir = logged_in(name, TASKMAN);
        let bin = dir.join("home/box-bin");
        script(&bin, "systemctl", SYSTEMCTL);
        script(&bin, "start", START);
        // The box's own state folder, not this one's, which the tests' ssh hands on.
        let profile = "PATH=\"$HOME/box-bin:$PATH\"\nunset XDG_STATE_HOME\n";
        std::fs::write(dir.join("home/.bash_profile"), profile).unwrap();
        let b = Self { bin, dir };
        b.sessions("your turn");
        b.set("active", "active\n");
        b.set("installed", running);
        let home = b.dir.join("home");
        let started =
            std::process::Command::new(b.bin.join("start")).env("HOME", home).status().unwrap();
        assert!(started.success());
        b.set("installed", installed);
        b.set("release", latest);
        std::fs::write(b.dir.join("latest"), format!("v{latest}")).unwrap();
        b
    }

    fn set(&self, file: &str, text: &str) {
        std::fs::write(self.bin.join(file), text).unwrap();
    }

    fn clear(&self, file: &str) {
        std::fs::remove_file(self.bin.join(file)).unwrap();
    }

    /// ENG-52's session is `state`, with nothing in the background.
    fn sessions(&self, state: &str) {
        self.session(&serde_json::json!({ "state": state }));
    }

    fn session(&self, session: &serde_json::Value) {
        let project = serde_json::json!({"project": "acme", "failed": [], "agents": [],
            "tickets": [{"key": "ENG-52", "session": session}]});
        let all = serde_json::json!({"projects": [project], "failed_projects": []});
        self.set("status", &all.to_string());
    }

    /// What it was asked to do since the last look.
    fn calls(&self) -> Vec<String> {
        let calls = std::fs::read_to_string(self.bin.join("calls")).unwrap_or_default();
        let _ = std::fs::remove_file(self.bin.join("calls"));
        calls.lines().map(String::from).collect()
    }

    /// The version that runs there; none when none does.
    fn runs(&self) -> Option<String> {
        let alive = self.dir.join("home/.local/state/taskman/inbox/alive");
        let alive: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(alive).ok()?).unwrap();
        Some(alive["version"].as_str().unwrap().to_string())
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let mut cmd = remote(&self.dir, &["update"]);
        let config = std::fs::read_to_string(self.dir.join("config.json")).unwrap();
        let config: serde_json::Value = serde_json::from_str(&config).unwrap();
        let releases = format!("{}/releases", config["remote_url"].as_str().unwrap());
        cmd.args(args).env("TASKMAN_RELEASES_URL", releases);
        cmd
    }

    /// `taskman remote update ARGS` with no terminal: its exit code and what it said.
    fn update(&self, args: &[&str], agent: bool) -> (Option<i32>, String) {
        let mut cmd = self.command(args);
        if agent {
            cmd.env("TASKMAN_TICKET", "ENG-52");
        }
        let out = cmd.output().unwrap();
        let said = [out.stdout, out.stderr].concat();
        (out.status.code(), String::from_utf8(said).unwrap())
    }

    /// The same in a terminal, each of `typed` sent as a question comes.
    fn in_a_terminal(&self, args: &[&str], typed: &[&str]) -> (Option<i32>, String) {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_taskman"));
        let as_a_person = self.command(args);
        cmd.args(as_a_person.get_args());
        for (k, v) in as_a_person.get_envs() {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            };
        }
        let (mut taskman, mut master) = common::spawn_in_pty(cmd);
        let (mut out, mut answered) = (Vec::new(), 0);
        let ended = common::wait_until(|| {
            common::read_pty(&mut master, &mut out);
            let asked = String::from_utf8_lossy(&out).matches("[y/N] ").count();
            if asked > answered {
                let answer = typed.get(answered).unwrap_or(&"\x03");
                master.write_all(answer.as_bytes()).unwrap();
                answered += 1;
            }
            taskman.try_wait().unwrap().is_some()
        });
        common::read_pty(&mut master, &mut out);
        if !ended {
            let _ = taskman.kill();
        }
        let status = taskman.wait().unwrap();
        let shown = String::from_utf8_lossy(&out).replace("\r\n", "\n");
        assert!(ended && answered == typed.len(), "asked {answered}, ended {ended}:\n{shown}");
        (status.code(), shown)
    }
}

impl Drop for Box {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.bin.join("serving"));
        let serves = self.bin.join("serves");
        let _ = common::wait_until(|| !serves.exists());
    }
}

fn says(said: &str, parts: &[&str]) {
    for part in parts {
        assert!(said.contains(part), "{part:?} isn't in:\n{said}");
    }
}

#[test]
fn installs_the_latest_release_and_restarts_into_it() {
    let b = Box::new("remote-update", "0.1.51", "0.1.51", "0.1.66");
    let (code, said) = b.in_a_terminal(&[], &[]);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["Your box runs taskman v0.1.51.\n", "Installed v0.1.66.\n"]);
    says(&said, &["Anyone attached is disconnected", "Your box runs taskman v0.1.66 now.\n"]);
    // How the box checked it, cleaned and cut short.
    let how = said.lines().find(|l| l.starts_with("Your box says: Checked against its checksum"));
    let how = how.unwrap_or_else(|| panic!("{said}"));
    assert!(how.contains("alone: no gh") && how.ends_with('…'), "{how}");
    assert!(!how.contains('\x1b') && how.chars().count() < 320, "{how}");
    // The box's own last words are for someone there.
    assert!(!said.contains("ctrl+a q"), "{said}");
    assert_eq!(b.calls(), [&["update"][..], &RESTARTED].concat());
    assert_eq!(b.runs().as_deref(), Some("0.1.66"));
    // Again, there's nothing to do.
    let (code, said) = b.in_a_terminal(&["--restart"], &[]);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["v0.1.66 is the latest release: nothing to install.", "nothing to restart."]);
    assert!(b.calls().is_empty());
}

#[test]
fn asks_before_it_stops_working_sessions() {
    let b = Box::new("remote-update-busy", "0.1.65", "0.1.66", "0.1.66");
    for (state, who) in [("working", "ENG-52 (acme) is working"), ("needs you", "needs you.")] {
        b.sessions(state);
        let (code, said) = b.in_a_terminal(&[], &["n\n"]);
        assert_eq!(code, Some(0), "{said}");
        says(&said, &[who, "isn't carried on", "Not restarted: your box still runs v0.1.65."]);
    }
    // Its turn over, with subagents still at work.
    b.session(&serde_json::json!({"state": "your turn", "background": 3}));
    let (code, said) = b.in_a_terminal(&[], &["n\n"]);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["On your box, ENG-52 (acme) has 3 background tasks.", "Not restarted"]);
    b.set("status", "taskman status: no");
    let (_, said) = b.in_a_terminal(&[], &["\n"]);
    says(&said, &["couldn't say which of its sessions are working", "Not restarted"]);
    assert!(b.calls().is_empty());
    let (code, said) = b.in_a_terminal(&[], &["y\n"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(b.calls(), RESTARTED);
    assert_eq!(b.runs().as_deref(), Some("0.1.66"));
}

#[test]
fn with_nobody_to_ask_it_installs_and_restarts_only_when_told_to() {
    let b = Box::new("remote-update-script", "0.1.65", "0.1.65", "0.1.66");
    // An agent can't tell it to, and nothing is sent.
    for option in ["--restart", "--breaking"] {
        let (code, said) = b.update(&[option], true);
        assert_eq!(code, Some(2), "{said}");
        says(&said, &["an agent can't use --restart or --breaking"]);
    }
    assert!(!b.dir.join("bin/ssh.pids").exists());
    let (code, said) = b.update(&[], true);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["Installed v0.1.66.", "still runs v0.1.65 until", "it's for the user"]);
    assert_eq!(b.calls(), ["update"]);
    // Nor does a script restart it unasked.
    let (_, said) = b.update(&[], false);
    says(&said, &["still runs v0.1.65 until", "--restart without one"]);
    assert!(b.calls().is_empty());
    b.sessions("working");
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(b.calls(), RESTARTED);
    assert_eq!(b.runs().as_deref(), Some("0.1.66"));
}

#[test]
fn a_release_with_breaking_changes_is_the_users_to_agree_to() {
    let b = Box::new("remote-update-breaking", "0.1.65", "0.1.66", "0.2.0");
    for agent in [true, false] {
        let (code, said) = b.update(&[], agent);
        assert_eq!(code, Some(1), "{said}");
        says(&said, &["v0.2.0 has breaking changes: see its notes", "Nothing was installed"]);
    }
    // One that can't be looked up may have them.
    std::fs::rename(b.dir.join("latest"), b.dir.join("later")).unwrap();
    let (code, said) = b.update(&[], true);
    assert_eq!(code, Some(1), "{said}");
    says(&said, &["couldn't find the latest release", "can't tell whether"]);
    std::fs::rename(b.dir.join("later"), b.dir.join("latest")).unwrap();
    assert!(b.calls().is_empty());
    // A no still brings in what was installed before, as --restart does with nobody to ask.
    let (code, said) = b.in_a_terminal(&[], &["n\n"]);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["/releases/tag/v0.2.0", "A restart starts v0.1.66, which your box has"]);
    assert_eq!(b.calls(), RESTARTED);
    assert_eq!(b.runs().as_deref(), Some("0.1.66"));
    // A yes to it is one to the restart, with nothing working.
    let (code, said) = b.in_a_terminal(&[], &["y\n"]);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(b.runs().as_deref(), Some("0.2.0"));
    b.calls();
    // Installed there by hand, the restart is what brings the changes.
    b.set("installed", "0.3.0");
    std::fs::write(b.dir.join("latest"), "v0.3.0").unwrap();
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(1), "{said}");
    says(&said, &["--restart and --breaking do it"]);
    let (_, said) = b.in_a_terminal(&["--restart"], &["n\n"]);
    says(&said, &["The restart starts a new version: v0.3.0 has breaking", "Not restarted"]);
    assert!(b.calls().is_empty());
    let (code, said) = b.update(&["--restart", "--breaking"], false);
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(b.runs().as_deref(), Some("0.3.0"));
}

#[test]
fn a_script_restarts_into_what_is_there_when_the_latest_release_waits_for_a_yes() {
    let b = Box::new("remote-update-held", "0.1.65", "0.1.66", "0.2.0");
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["v0.2.0 has breaking changes", "Only --breaking installs it"]);
    says(&said, &["Not installed. A restart starts v0.1.66", "Your box runs taskman v0.1.66 now."]);
    assert_eq!(b.calls(), RESTARTED);
    // With nothing to restart, it's what it couldn't do.
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(1), "{said}");
    says(&said, &["Nothing was installed"]);
}

/// It comes out between this PC's look and the box's.
#[test]
fn a_breaking_release_nobody_agreed_to_is_asked_about_before_the_restart() {
    for agent in [true, false] {
        let b = Box::new("remote-update-race", "0.1.65", "0.1.65", "0.2.0");
        std::fs::write(b.dir.join("latest"), "v0.1.66").unwrap();
        if agent {
            let (code, said) = b.update(&[], true);
            assert_eq!(code, Some(0), "{said}");
            says(&said, &["Installed v0.2.0.", "it's for the user"]);
        } else {
            let (code, said) = b.in_a_terminal(&["--restart"], &["n\n"]);
            assert_eq!(code, Some(0), "{said}");
            says(&said, &["The restart starts a new version: v0.2.0 has breaking changes"]);
        }
        assert_eq!(b.calls(), ["update"]);
        assert_eq!(b.runs().as_deref(), Some("0.1.65"));
    }
}

#[test]
fn a_failure_says_what_runs_and_what_to_do() {
    let b = Box::new("remote-update-fails", "0.1.65", "0.1.65", "0.1.66");
    b.set("update-fails", "taskman update: the archive doesn't match\x1b[2J its checksum\n");
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(1), "{said}");
    says(&said, &["the update failed on your box, which still has v0.1.65: taskman update: the"]);
    assert!(!said.contains('\x1b'), "{said:?}");
    assert_eq!(b.calls(), ["update"]);
    b.clear("update-fails");
    // The connection ends as it installs, which goes on: the next run finds it.
    b.set("update-drops", "");
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(1), "{said}");
    says(&said, &["may have carried on at your box", "again is safe"]);
    assert!(common::wait_until(|| {
        std::fs::read_to_string(b.bin.join("installed")).unwrap() == "0.1.66"
    }));
    assert_eq!(b.calls(), ["update"]);
    b.set("restart-refused", "");
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(1), "{said}");
    says(&said, &["taskman wasn't restarted, and still runs v0.1.65 on your box: Access denied."]);
    b.clear("restart-refused");
    // As it restarts, which goes on too, and is waited for.
    b.set("restart-drops", "");
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["Your box runs taskman v0.1.66 now."]);
    b.set("installed", "0.1.67");
    b.set("stays-down", "");
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(1), "{said}");
    says(&said, &["taskman isn't running", "(its service: stopped: it failed (exit-code))"]);
    says(&said, &["`taskman remote attach` goes in, and starts taskman if it isn't running"]);
    assert_eq!(b.runs(), None);
    // And from then on.
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["taskman isn't running on your box: `taskman remote attach` starts v0.1.67."]);
}

#[test]
fn a_taskman_it_cant_restart_is_left_alone() {
    let b = Box::new("remote-update-by-hand", "0.1.65", "0.1.66", "0.1.66");
    b.set("active", "inactive\n");
    for (args, code) in [(&[][..], 0), (&["--restart"], 1)] {
        let (got, said) = b.update(args, false);
        assert_eq!(got, Some(code), "{said}");
        says(&said, &["can't be restarted from here", "quit it there and start it again"]);
    }
    assert!(b.calls().is_empty());
    // Nothing to restart, whoever runs it.
    b.set("installed", "0.1.65");
    std::fs::write(b.dir.join("latest"), "v0.1.65").unwrap();
    let (code, said) = b.update(&["--restart"], false);
    assert_eq!(code, Some(0), "{said}");
    says(&said, &["Your box runs v0.1.65: nothing to restart."]);
    b.set("installed", "0.1.66");
    // An older taskman's install of its own ahead on the PATH: the update changes another.
    std::fs::write(b.dir.join("latest"), "v0.1.67").unwrap();
    let (code, said) = b.update(&[], false);
    assert_eq!(code, Some(1), "{said}");
    says(&said, &["there is still v0.1.66, not v0.1.67"]);
}
