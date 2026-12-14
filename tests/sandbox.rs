//! Sandboxed sessions as the real binary sees them.

mod common;

use common::{project, scratch_dir, taskman};
use std::process::Stdio;

/// What `taskman resume ENG-1` says on its way out.
fn resume(dir: &std::path::Path) -> (Option<i32>, String) {
    let out = taskman(dir)
        .args(["resume", "ENG-1"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// `taskman resume` starts no session of a sandboxed project's, nor one with a clone: it would run
/// unsandboxed, outside the TUI, which alone starts them sandboxed.
#[test]
fn a_sandboxed_session_is_not_resumed_outside_taskman() {
    let dir = scratch_dir("sandbox-resume");
    project(&dir, &["ENG-1"]);
    let path = dir.join("state/taskman/tickets.json");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for change in [
        |s: &mut serde_json::Value| s["projects"][0]["sandboxed"] = true.into(),
        |s: &mut serde_json::Value| s["tickets"][0]["clone"] = "0123456789abcdef".into(),
    ] {
        let mut saved = saved.clone();
        change(&mut saved);
        std::fs::write(&path, saved.to_string()).unwrap();
        let (code, said) = resume(&dir);
        assert_eq!(code, Some(1), "{said}");
        assert!(
            said.contains("ENG-1 is sandboxed, and a sandboxed session can't be resumed"),
            "{said}"
        );
    }
}
