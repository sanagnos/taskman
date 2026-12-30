//! `taskman voice` refusing before it reaches a box: while the setting is off, with no terminal,
//! and when an agent would open the microphone. Nothing here opens a device or runs ssh.
#![cfg(target_os = "macos")]

mod common;

use std::process::Stdio;

#[test]
fn it_refuses_while_off_without_a_terminal_and_for_an_agent() {
    let dir = common::scratch_dir("voice");
    let config = dir.join("config.json");
    let refused = |args: &[&str], agent: bool, why: &str| {
        let mut cmd = common::taskman(&dir);
        cmd.args(args).env("TASKMAN_CONFIG", &config).stdin(Stdio::null());
        if agent {
            cmd.env("CLAUDECODE", "1");
        }
        let out = cmd.output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {err}");
        assert!(err.contains(why), "{args:?}: {err}");
    };
    refused(&["voice", "setup", "acme"], false, "it's off");
    refused(&["voice", "open", "acme"], false, "it's off");
    std::fs::write(&config, r#"{"voice": true}"#).unwrap();
    refused(&["voice", "open", "acme"], true, "an agent can't open the microphone");
    refused(&["voice", "setup", "acme"], false, "it needs a terminal");
    refused(&["voice", "open"], false, "say what to do, and with which box");
    refused(&["voice", "listen", "acme"], false, "unknown command listen");
}
