//! `taskman project add` through a running taskman: a session's request waits for the user to
//! approve it there, and adds nothing when they decline; approved, the project's first agent
//! starts in the folder. A project alone from the user's own shell is added without asking.

mod common;

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn project_add(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = common::taskman(dir);
    cmd.args(["project", "add"]).args(args).current_dir(dir).stdin(Stdio::null());
    cmd
}

/// `taskman project add` as the lead agent's session runs it, started without waiting for it.
fn session_asks(dir: &Path, repo: &Path, args: &[&str]) -> std::process::Child {
    project_add(dir, args)
        .env("TASKMAN_REPO", repo)
        .env("TASKMAN_TICKET", "acme-lead")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn said(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// The folders of the projects saved, in order.
fn projects(dir: &Path) -> Vec<String> {
    let text = std::fs::read(dir.join("state/taskman/tickets.json")).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&text).unwrap();
    let list = saved["projects"].as_array().unwrap();
    list.iter().map(|p| p["repo"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_sessions_project_waits_for_the_user() {
    let dir = common::scratch_dir("project-add-asks").canonical();
    let repo = common::project(&dir, &[]);
    for name in ["web", "api"] {
        std::fs::create_dir(dir.join(name)).unwrap();
        common::sh(&dir.join(name), "git init -q && mkdir sub");
    }
    let mut tui = common::Tui::start(
        "a_sessions_project_waits_for_the_user",
        &dir,
        common::stubbed(&dir),
        Duration::from_secs(60),
    );
    let alive = dir.join("state/taskman/inbox/alive");
    tui.wait_until("taskman's inbox heartbeat", || alive.exists());
    // The dialog ignores keys for its first 1.5 s, so a key sent sooner is lost.
    let armed = |tui: &common::Tui, shown: Instant| {
        tui.wait_until("the dialog to take keys", || shown.elapsed() > Duration::from_millis(1700));
    };

    tui.step("declining a project");
    let declined = session_asks(&dir, &repo, &["web"]);
    tui.wait_text("acme-lead (acme) asks to add a project");
    let shown = Instant::now();
    tui.wait_text("Folder, a git repository");
    assert_eq!(projects(&dir).len(), 1, "added before the user answered");
    armed(&tui, shown);
    tui.send(b"\x1b");
    let out = declined.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    assert!(said(&out).starts_with("taskman project: the user declined the project in "));
    assert_eq!(projects(&dir).len(), 1);

    tui.step("approving one, named by a folder inside it, with its first agent");
    let approved = session_asks(&dir, &repo, &["web/sub", "--agent", "lead", "--role", "Plan"]);
    tui.wait_text("asks to add a project with agent");
    let shown = Instant::now();
    armed(&tui, shown);
    tui.send(b"\r");
    let out = approved.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", said(&out));
    assert!(said(&out).starts_with("Added project web, in "), "{}", said(&out));
    let web = dir.join("web");
    assert_eq!(projects(&dir)[1..], [web.display().to_string()]);
    let cwd = dir.join("web-lead.cwd");
    tui.wait_until("the agent's session", || {
        std::fs::read_to_string(&cwd).is_ok_and(|at| Path::new(at.trim()) == web)
    });

    tui.step("adding one from the user's own shell");
    let out = project_add(&dir, &["api", "--name", "API"]).output().unwrap();
    assert!(out.status.success(), "{}", said(&out));
    assert!(said(&out).starts_with("Added project API, in "), "{}", said(&out));
    assert_eq!(projects(&dir).len(), 3);
    let again = project_add(&dir, &["api"]).output().unwrap();
    assert_eq!(again.status.code(), Some(1), "{}", said(&again));
    assert!(said(&again).contains("already a project"), "{}", said(&again));
    tui.quit();
}

/// With taskman closed nothing is added: the request waits, a session's for the user.
#[test]
fn a_project_waits_for_a_closed_taskman() {
    let dir = common::scratch_dir("project-add-closed").canonical();
    let repo = common::project(&dir, &[]);
    std::fs::create_dir(dir.join("web")).unwrap();
    let out = session_asks(&dir, &repo, &["web"]).wait_with_output().unwrap();
    assert!(out.status.success(), "{}", said(&out));
    assert!(said(&out).starts_with("taskman isn't running; it asks the user to approve the"));
    let out = project_add(&dir, &["web"]).output().unwrap();
    assert!(said(&out).starts_with("taskman isn't running; the project in "), "{}", said(&out));
    // What the start would refuse is refused now, without another project's name in a session.
    let out = session_asks(&dir, &repo, &["repo"]).wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    assert!(said(&out).trim_end().ends_with("repo is already a project in taskman"));
    let out = project_add(&dir, &["web", "--name", "acme"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    assert!(said(&out).contains("already called acme"), "{}", said(&out));
    let out = project_add(&dir, &["gone"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(said(&out).contains("isn't there"), "{}", said(&out));
    assert_eq!(projects(&dir).len(), 1);
}

/// taskman ending with the dialog open tells the command so, which would wait for an answer that
/// never comes.
#[test]
fn a_quit_answers_the_command_that_waits() {
    let dir = common::scratch_dir("project-add-quit").canonical();
    let repo = common::project(&dir, &[]);
    std::fs::create_dir(dir.join("web")).unwrap();
    let mut tui = common::Tui::start(
        "a_quit_answers_the_command_that_waits",
        &dir,
        common::stubbed(&dir),
        Duration::from_secs(60),
    );
    let alive = dir.join("state/taskman/inbox/alive");
    tui.wait_until("taskman's inbox heartbeat", || alive.exists());
    let asks = session_asks(&dir, &repo, &["web"]);
    tui.wait_text("acme-lead (acme) asks to add a project");
    // SAFETY: sends a signal; no memory is involved.
    unsafe { libc::kill(tui.child.id().cast_signed(), libc::SIGTERM) };
    let out = asks.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", said(&out));
    assert!(said(&out).contains("taskman closed before this was answered"), "{}", said(&out));
    tui.wait_exit();
    assert_eq!(projects(&dir).len(), 1);
}
