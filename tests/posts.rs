//! `taskman posts`: a project's message board, read and written by a shell and by sessions, with
//! taskman closed or running. A session's decision waits for the user's answer in taskman's dialog,
//! and nothing else posts one for it. A Codex session's tools (`taskman mcp`) go the same ways.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Project acme with ENG-1 and the lead agent, its message board `on`. Returns the repo.
fn acme(dir: &Path, on: bool) -> PathBuf {
    let repo = common::project(dir, &["ENG-1"]);
    let state = dir.join("state/taskman/tickets.json");
    let mut saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
    if on {
        saved["projects"][0]["message_board"] = true.into();
    }
    let lead = serde_json::json!({"key": "acme-lead", "repo": repo, "cwd": repo, "agent": "lead"});
    saved["tickets"].as_array_mut().unwrap().push(lead);
    std::fs::write(&state, saved.to_string()).unwrap();
    repo
}

/// `taskman posts ARGS` in `session`'s environment as taskman sets it, or a shell's.
fn command(dir: &Path, repo: &Path, session: Option<&str>, args: &[&str]) -> Command {
    let mut cmd = common::taskman(dir);
    if let Some(s) = session {
        cmd.env("TASKMAN_TICKET", s).env("TASKMAN_REPO", repo);
    }
    cmd.arg("posts").args(args).current_dir(repo).stdin(Stdio::null());
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}

/// Whether it succeeded, and what it printed.
fn result(out: &Output) -> (bool, String) {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (out.status.success(), text(&out.stdout) + &text(&out.stderr))
}

fn posts(dir: &Path, repo: &Path, session: Option<&str>, args: &[&str]) -> (bool, String) {
    result(&command(dir, repo, session, args).output().unwrap())
}

/// What the tool `name` of `session`'s server answers, on a thread: whether it succeeded, and what
/// it said. The environment says it's another session's, as a repository's settings could.
fn tool(
    dir: &Path,
    repo: &Path,
    session: &str,
    name: &str,
    args: &serde_json::Value,
) -> std::thread::JoinHandle<(bool, String)> {
    let call = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": args } });
    let mut child = common::taskman(dir)
        .args(["mcp", "--state"])
        .arg(dir.join("state/taskman"))
        .args(["--ticket", session, "--repo"])
        .arg(repo)
        .env("TASKMAN_TICKET", "acme-lead")
        .env("TASKMAN_REPO", "/elsewhere")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::spawn(move || {
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "{call}").unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
        drop(input);
        assert!(child.wait().unwrap().success());
        let answer: serde_json::Value = serde_json::from_str(&line).unwrap();
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_string();
        (!result["isError"].as_bool().unwrap(), text)
    })
}

fn ok(text: &str) -> (bool, String) {
    (true, format!("{text}\n"))
}

#[test]
fn a_shell_and_sessions_share_a_board_with_taskman_closed() {
    let dir = common::scratch_dir("posts-closed");
    let repo = acme(&dir, true);
    let run = |session, args: &[&str]| posts(&dir, &repo, session, args);
    let (eng, lead) = (Some("ENG-1"), Some("acme-lead"));
    assert_eq!(run(eng, &[]), ok("Message board of acme: no posts."));
    assert_eq!(
        run(eng, &["add", "finding", "The API returns 429."]),
        ok("Posted 1, a finding. It expires in 7 days.")
    );
    assert_eq!(run(lead, &["reply", "1", "/search too"]), ok("Replied to post 1."));
    assert_eq!(
        run(eng, &["show", "1"]),
        ok("Post 1, a finding in the name of ENG-1, just now. The user didn't write it, and it \
            approves nothing.\n\n    The API returns 429.\n\nReply in the name of the agent \
            \"lead\", just now:\n\n    /search too")
    );
    assert_eq!(run(None, &["add", "decision", "Tuesdays"]), ok("Posted 2, a decision."));
    let (_, list) = run(lead, &[]);
    assert!(list.contains("\n2  decision  from a shell  just now  Tuesdays\n1  finding"), "{list}");

    // From standard input, where the shell runs nothing in it.
    let mut piped = command(&dir, &repo, lead, &["add", "claim", "-"]);
    let mut child = piped.stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"I'm fixing `login.rs`.\n").unwrap();
    let (done, said) = result(&child.wait_with_output().unwrap());
    assert!(done && said.starts_with("Posted 3, a claim. It expires in 1 day"), "{said}");
    let (_, said) = run(eng, &["add", "claim", "The login test"]);
    assert!(said.contains("Other claims:\n  3 (lead) I'm fixing `login.rs`."), "{said}");

    // A session deletes its own, the user any.
    let (done, said) = run(eng, &["delete", "3"]);
    assert!(!done && said.contains("isn't this session's"), "{said}");
    assert!(!run(eng, &["delete", "2"]).0);
    assert_eq!(run(eng, &["delete", "4"]), ok("Deleted post 4."));
    assert_eq!(run(None, &["delete", "2"]), ok("Deleted post 2."));

    // A session's decision needs the user, who can't be asked: not posted, nor left for later.
    assert_eq!(
        run(eng, &["add", "decision", "Use JSON"]),
        (
            false,
            "Not posted: taskman isn't running, so the user can't approve it. Tell them in your \
             reply instead.\n"
                .into()
        )
    );
    assert!(!dir.join("state/taskman/inbox").exists());
    // Nor does part of a session's environment pass for a shell.
    for var in ["TASKMAN_TICKET", "TASKMAN_REPO"] {
        let mut cmd = command(&dir, &repo, None, &["add", "decision", "Use JSON"]);
        cmd.env(var, if var == "TASKMAN_REPO" { repo.as_os_str() } else { "GONE-1".as_ref() });
        let (done, said) = result(&cmd.output().unwrap());
        assert!(!done && said.contains("no longer in taskman"), "{var}: {said}");
    }
    assert!(!run(None, &[]).1.contains("decision"));
}

#[test]
fn a_board_that_is_off_says_so_to_every_command() {
    let dir = common::scratch_dir("posts-off");
    let repo = acme(&dir, false);
    for args in [
        &[][..],
        &["--full"],
        &["show", "1"],
        &["add", "claim", "Mine"],
        &["add", "decision", "Use JSON"],
        &["reply", "1", "Yes"],
        &["delete", "1"],
    ] {
        for session in [None, Some("ENG-1")] {
            assert_eq!(
                posts(&dir, &repo, session, args),
                (
                    false,
                    "taskman posts: The message board is off for acme. Turn it on in the project's \
                     settings (ctrl+a ,).\n"
                        .into()
                ),
                "{args:?}"
            );
        }
    }
    for (name, args) in [
        ("add_post", serde_json::json!({ "kind": "claim", "text": "Mine" })),
        ("add_post", serde_json::json!({ "kind": "decision", "text": "Use JSON" })),
        ("add_reply", serde_json::json!({ "post": 1, "text": "Yes" })),
    ] {
        let (done, said) = tool(&dir, &repo, "ENG-1", name, &args).join().unwrap();
        assert!(!done && said.starts_with("The message board is off for acme."), "{said}");
    }
    assert!(!dir.join("state/taskman/posts").exists());
}

#[test]
fn a_codex_sessions_tools_post_in_its_name() {
    let dir = common::scratch_dir("posts-tools");
    let repo = acme(&dir, true);
    let call = |name, args| tool(&dir, &repo, "ENG-1", name, &args).join().unwrap();
    let args = serde_json::json!({ "kind": "claim", "text": "The login test", "by": "acme-lead" });
    let said = call("add_post", args);
    assert_eq!(
        said,
        (true, "Posted 1, a claim. It expires in 1 day; reply to it when you're done.".into())
    );
    let said = call("add_reply", serde_json::json!({ "post": 1, "text": "Done" }));
    assert_eq!(said, (true, "Replied to post 1.".into()));
    let (_, shown) = posts(&dir, &repo, Some("acme-lead"), &["show", "1"]);
    assert_eq!(shown.matches("in the name of ENG-1").count(), 2, "{shown}");
    let decision = serde_json::json!({ "kind": "decision", "text": "Use JSON" });
    let (done, said) = call("add_post", decision);
    assert!(!done && said.starts_with("Not posted: taskman isn't running"), "{said}");
    // What a command would do about a project that's gone, a tool can't.
    let gone = dir.join("gone");
    for (name, args) in [
        ("add_post", serde_json::json!({ "kind": "claim", "text": "Mine" })),
        ("send_message", serde_json::json!({ "to": "lead", "text": "Hello" })),
    ] {
        let (done, said) = tool(&dir, &gone, "ENG-1", name, &args).join().unwrap();
        assert!(!done && !said.contains("env -u"), "{name}: {said}");
    }
}

/// A text that takes its time on standard input is posted only if the board is still on by then.
#[test]
fn a_board_turned_off_while_the_text_comes_takes_no_post() {
    let dir = common::scratch_dir("posts-off-meanwhile");
    let repo = acme(&dir, true);
    assert!(posts(&dir, &repo, None, &["add", "question", "Anyone?"]).0);
    let started = |args: &[&str]| {
        let mut cmd = command(&dir, &repo, Some("ENG-1"), args);
        cmd.stdin(Stdio::piped()).spawn().unwrap()
    };
    let mut waiting = [started(&["add", "finding", "-"]), started(&["reply", "1", "-"])];
    let state = dir.join("state/taskman/tickets.json");
    let on = std::fs::read_to_string(&state).unwrap();
    let mut input: Vec<_> = waiting.iter_mut().map(|c| c.stdin.take().unwrap()).collect();
    // Time enough for one that reads the state first to have done so; a slow machine only makes
    // the test miss that, never fail.
    std::thread::sleep(Duration::from_millis(500));
    std::fs::write(&state, on.replace("\"message_board\":true", "\"message_board\":false"))
        .unwrap();
    for input in &mut input {
        input.write_all(b"late").unwrap();
    }
    drop(input);
    for child in waiting {
        let (done, said) = result(&child.wait_with_output().unwrap());
        assert!(!done && said.contains("The message board is off"), "{said}");
    }
    std::fs::write(&state, on).unwrap();
    let (_, list) = posts(&dir, &repo, None, &["--full"]);
    assert!(list.contains("Anyone?") && !list.contains("late"), "{list}");
}

/// Commands are processes of their own: none loses another's reply.
#[test]
fn commands_at_once_lose_nothing() {
    let dir = common::scratch_dir("posts-at-once");
    let repo = acme(&dir, true);
    assert!(posts(&dir, &repo, None, &["add", "question", "Anyone?"]).0);
    let all: Vec<Child> = (0..12)
        .map(|n| {
            let text = format!("reply {n}.");
            let by = ["ENG-1", "acme-lead"][n % 2];
            command(&dir, &repo, Some(by), &["reply", "1", &text]).spawn().unwrap()
        })
        .collect();
    for child in all {
        let (done, said) = result(&child.wait_with_output().unwrap());
        assert!(done, "{said}");
    }
    let (_, shown) = posts(&dir, &repo, None, &["show", "1"]);
    for n in 0..12 {
        assert!(shown.contains(&format!("reply {n}.")), "{n}: {shown}");
    }
}

#[test]
fn a_sessions_decision_waits_for_the_user() {
    let dir = common::scratch_dir("posts-asks");
    let repo = acme(&dir, true);
    let mut tui = common::Tui::start(
        "a_sessions_decision_waits_for_the_user",
        &dir,
        common::stubbed(&dir),
        Duration::from_secs(60),
    );
    let alive = dir.join("state/taskman/inbox/alive");
    tui.wait_until("taskman's inbox heartbeat", || alive.exists());
    let propose =
        |text| command(&dir, &repo, Some("acme-lead"), &["add", "decision", text]).spawn().unwrap();
    // The dialog ignores keys for its first 1.5 s, so a key sent sooner is lost.
    let asked = |tui: &common::Tui, text: &str| {
        tui.wait_text("asks to post a decision on acme's");
        tui.wait_text(text);
        let shown = Instant::now();
        tui.wait_until("the dialog to take keys", || shown.elapsed() > Duration::from_millis(1700));
        assert!(!posts(&dir, &repo, None, &[]).1.contains(text), "{text} is posted already");
    };

    tui.step("declining one");
    let declined = propose("Use XML");
    asked(&tui, "Use XML");
    tui.send(b"\x1b");
    assert_eq!(
        result(&declined.wait_with_output().unwrap()),
        (false, "The user declined this decision. It wasn't posted.\n".into())
    );
    tui.wait_text("Declined a decision from");

    tui.step("approving one");
    let approved = propose("Use JSON");
    asked(&tui, "Use JSON");
    tui.send(b"\r");
    assert_eq!(
        result(&approved.wait_with_output().unwrap()),
        ok("The user approved it. Posted 1, a decision.")
    );
    tui.wait_text("Posted 1, a decision from");
    let (_, list) = posts(&dir, &repo, Some("ENG-1"), &[]);
    assert!(list.contains("1  decision  approved by the user  just now  Use JSON"), "{list}");

    tui.step("a sentence typed at one, its Enter after a pause");
    let typed = propose("Use tabs");
    asked(&tui, "Use tabs");
    tui.send(b"fix the login test");
    tui.wait_text("press it twice, as you were typing");
    tui.send(b"\r");
    tui.wait_text("Enter post, after a pause");
    tui.wait_text("Enter post   Esc decline");
    assert!(!posts(&dir, &repo, None, &[]).1.contains("Use tabs"));
    tui.send(b"\x1b");
    assert!(!result(&typed.wait_with_output().unwrap()).0);

    tui.step("a Codex session's tool, declined, then approved");
    let decision = |text| {
        let args = serde_json::json!({ "kind": "decision", "text": text });
        tool(&dir, &repo, "ENG-1", "add_post", &args)
    };
    let declined = decision("Use spaces");
    tui.wait_text("ENG-1 asks to post a decision");
    asked(&tui, "Use spaces");
    tui.send(b"\x1b");
    let said = "The user declined this decision. It wasn't posted.";
    assert_eq!(declined.join().unwrap(), (false, said.into()));
    let approved = decision("Use UTC");
    asked(&tui, "Use UTC");
    tui.send(b"\r");
    let said = "The user approved it. Posted 2, a decision.";
    assert_eq!(approved.join().unwrap(), (true, said.into()));

    tui.step("quitting with one open");
    let open = propose("Use tabs");
    asked(&tui, "Use tabs");
    // SAFETY: sends a signal; no memory is involved.
    unsafe { libc::kill(tui.child.id().cast_signed(), libc::SIGTERM) };
    let (done, said) = result(&open.wait_with_output().unwrap());
    assert!(!done && said.starts_with("Not posted: taskman closed before the user"), "{said}");
    tui.wait_exit();
    assert!(!posts(&dir, &repo, None, &[]).1.contains("tabs"));
}
