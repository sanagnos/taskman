//! `taskman remote park` through the real binary, with `common::remote`'s stand-ins for the service
//! and ssh: what's at work on the box is named before the service is asked for anything, an agent
//! is refused, and the link comes with what the service says is kept and lost.

mod common;

use common::remote::{logged_in, remote};
use std::io::Write;
use std::path::Path;
use std::process::Command;

const TASKMAN: &str = r#"#!/bin/sh
case "$*" in
  "status --all-projects --json") cat "$HOME/status" ;;
  *) exit 2 ;;
esac
"#;

/// A box where ENG-52's session is `state`.
fn the_box(name: &str, state: &str) -> common::Scratch {
    let dir = logged_in(name, TASKMAN);
    let ticket = serde_json::json!({"key": "ENG-52", "session": {"state": state}});
    let project = serde_json::json!({"project": "acme", "failed": [], "agents": [],
        "tickets": [ticket]});
    let all = serde_json::json!({"projects": [project], "failed_projects": []});
    std::fs::write(dir.join("home/status"), all.to_string()).unwrap();
    dir
}

fn asked(dir: &Path) -> bool {
    dir.join("parks").exists()
}

fn ended(cmd: &mut Command) -> (Option<i32>, String) {
    let out = cmd.output().unwrap();
    (out.status.code(), String::from_utf8([out.stdout, out.stderr].concat()).unwrap())
}

/// `taskman remote park` in a terminal, its question answered with `answer`.
fn in_a_terminal(dir: &Path, answer: &str) -> (Option<i32>, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_taskman"));
    let as_a_person = remote(dir, &["park"]);
    cmd.args(as_a_person.get_args());
    for (k, v) in as_a_person.get_envs() {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    let (mut taskman, mut master) = common::spawn_in_pty(cmd);
    let (mut out, mut answered) = (Vec::new(), false);
    let ended = common::wait_until(|| {
        common::read_pty(&mut master, &mut out);
        if !answered && String::from_utf8_lossy(&out).contains("[y/N] ") {
            assert!(!asked(dir), "asked for before the answer");
            master.write_all(answer.as_bytes()).unwrap();
            answered = true;
        }
        taskman.try_wait().unwrap().is_some()
    });
    common::read_pty(&mut master, &mut out);
    let said = String::from_utf8_lossy(&out).replace("\r\n", "\n");
    if !ended {
        let _ = taskman.kill();
        panic!("it didn't end: {said}");
    }
    (taskman.wait().unwrap().code(), said)
}

#[test]
fn an_agent_is_refused_before_anything_is_sent() {
    let dir = the_box("remote-park-agent", "your turn");
    let (code, said) = ended(remote(&dir, &["park"]).env("TASKMAN_TICKET", "ENG-52"));
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("an agent can't run `taskman remote park`"), "{said}");
    assert!(!asked(&dir));
}

#[test]
fn a_box_with_nothing_at_work_is_parked_once_its_confirmed() {
    let dir = the_box("remote-park-idle", "your turn");
    let (code, said) = ended(&mut remote(&dir, &["park"]));
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("To park your box box_a1, open this link"), "{said}");
    let points = "/page?request=op_a1\n\nThe service says:\n  - Kept: this.\n  - Lost: that.\n\n";
    assert!(said.contains(points), "{said}");
    assert!(said.contains("Your box box_a1 is parked: `taskman remote up` brings it back."));
    assert!(!dir.join("remote/ssh_config").exists() && dir.join("remote/id_ed25519").exists());
}

#[test]
fn sessions_at_work_are_named_and_asked_about_first() {
    let dir = the_box("remote-park-busy", "working");
    let (code, said) = ended(&mut remote(&dir, &["park"]));
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("ENG-52 (acme) is working"), "{said}");
    assert!(said.contains("Nothing was asked of the service"), "{said}");
    let (code, said) = in_a_terminal(&dir, "n\n");
    assert_eq!(code, Some(10), "{said}");
    assert!(!asked(&dir));
    let (code, said) = in_a_terminal(&dir, "y\n");
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("On your box, ENG-52 (acme) is working."), "{said}");
    assert!(asked(&dir));
}
