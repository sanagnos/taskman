//! What a session's CLI is started with, as the real binary starts it: in the pane, through
//! `taskman resume` after a hand-off, and back in the pane. taskman runs as if inside Claude Code
//! and tmux, whose variables must not reach the CLI, with a stub `tmux` that records what it's
//! asked so no tmux server is involved.

mod common;

use common::{Tui, scratch_dir, script, stub_tools, stubbed};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

const SID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

/// Set in the shell taskman runs in when that shell is a Claude Code session (its identity
/// included) in Codex's sandbox, in tmux.
const NESTED: [(&str, &str); 14] = [
    ("CLAUDECODE", "1"),
    ("CLAUDE_CODE_ENTRYPOINT", "cli"),
    ("CLAUDE_CODE_SSE_PORT", "41234"),
    ("CLAUDE_CODE_CHILD_SESSION", "1"),
    ("CLAUDE_CODE_SESSION_ID", "11111111-2222-4333-8444-555555555555"),
    ("CLAUDE_CODE_MESSAGING_SOCKET", "/nonexistent/cc-socks/1.sock"),
    ("CLAUDE_CODE_MESSAGING_TOKEN", "not-a-real-token"),
    ("CLAUDE_PID", "4242"),
    ("CLAUDE_CODE_EXECPATH", "/nonexistent/claude"),
    ("CLAUDE_CODE_SESSION_ATTENDED", "1"),
    ("CODEX_SANDBOX", "seatbelt"),
    ("CODEX_SANDBOX_NETWORK_DISABLED", "1"),
    ("TMUX", "/nonexistent/tmux-test,1,0"),
    ("TMUX_PANE", "%1"),
];

/// How many of `NESTED` are a Claude Code or Codex session's; the rest are tmux's, which only the
/// pane takes out.
const SESSION_VARS: usize = 12;

/// What configures Claude Code, in the same shell: named like the session's variables, and must
/// reach the CLI.
const CONFIGURED: [(&str, &str); 2] =
    [("CLAUDE_CODE_USE_BEDROCK", "0"), ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "8192")];

/// Project acme with ticket ENG-1 in `dir`, whose conversation `SID` has a transcript. Returns
/// the repo.
fn fixture(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("workplan/todo")).unwrap();
    std::fs::write(repo.join("workplan/todo/ENG-1-test.md"), "# test\n").unwrap();
    let state = dir.join("state/taskman");
    std::fs::create_dir_all(&state).unwrap();
    let tickets = serde_json::json!({
        "projects": [{"name": "acme", "repo": repo, "tracker": {"provider": "local", "site": "workplan", "key": "ENG"}}],
        "tickets": [{"key": "ENG-1", "repo": repo, "cwd": repo, "session_id": SID}],
    });
    std::fs::write(state.join("tickets.json"), tickets.to_string()).unwrap();
    let transcripts = dir.join("claude-config/projects/acme");
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(transcripts.join(format!("{SID}.jsonl")), "{}\n").unwrap();
    repo
}

/// A CLI that records each start in `dir`: `launch<N>.args` and `launch<N>.env`, NUL-separated,
/// and `launch<N>.pid`; then it waits until it's stopped.
fn recording_cli(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
d='DIR'
n=$(ls "$d" | grep -c '^launch[0-9]*\.args$')
perl -e 'print map { "$_\0" } sort map { "$_=$ENV{$_}" } keys %ENV' > "$d/launch$n.env"
perl -e 'print map { "$_\0" } @ARGV' -- "$@" > "$d/launch$n.part"
echo $$ > "$d/launch$n.pid"
mv "$d/launch$n.part" "$d/launch$n.args"
echo "stub ready"
exec sleep 300
"#;
    script(dir, "claude", &text.replace("DIR", &dir.display().to_string()))
}

/// A `tmux` that answers what taskman asks it and records the rest in `dir`: the buffer it's
/// given (`tmux.buffer`) and a new window's arguments (`tmux.window`, NUL-separated).
fn stub_tmux(bin: &Path, dir: &Path) {
    let text = r#"#!/bin/sh
d='DIR'
case "$1" in
  load-buffer) cat > "$d/tmux.part" && mv "$d/tmux.part" "$d/tmux.buffer";;
  show|show-options) case "$*" in *prefix*) echo C-b;; *) echo on;; esac;;
  new-window) perl -e 'print map { "$_\0" } @ARGV' -- "$@" > "$d/tmux.part" && mv "$d/tmux.part" "$d/tmux.window";;
  *) exit 1;;
esac
"#;
    script(bin, "tmux", &text.replace("DIR", &dir.display().to_string()));
}

fn fields(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    text.split_terminator('\0').map(str::to_string).collect()
}

/// Launch `n`'s arguments, once the CLI has written them.
fn args(tui: &Tui, n: usize) -> Vec<String> {
    let path = tui.dir.join(format!("launch{n}.args"));
    tui.wait_until(&format!("launch {n} not recorded"), || path.exists());
    fields(&path)
}

fn env(dir: &Path, n: usize) -> BTreeMap<String, String> {
    let lines = fields(&dir.join(format!("launch{n}.env")));
    lines.iter().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect()
}

fn pid(dir: &Path, n: usize) -> i32 {
    let text = std::fs::read_to_string(dir.join(format!("launch{n}.pid"))).unwrap();
    text.trim().parse().unwrap()
}

#[test]
fn a_session_starts_the_same_in_the_pane_and_outside_and_nothing_nested_reaches_it() {
    let dir = scratch_dir("launch");
    let repo = fixture(&dir);
    let mut cmd = stubbed(&dir);
    stub_tmux(&dir.join("bin"), &dir);
    cmd.env("TASKMAN_CLAUDE", recording_cli(&dir))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"))
        .env("COLORTERM", "truecolor")
        .env("ACME_KEPT", "1")
        .envs(NESTED)
        .envs(CONFIGURED);
    let mut tui = Tui::start("launch", &dir, cmd, Duration::from_secs(90));

    // In the pane: resumed, with the hooks, the name and the brief.
    let pane = args(&tui, 0);
    assert_eq!(pane[..2], ["--resume", SID]);
    let settings: serde_json::Value = serde_json::from_str(&pane[3]).unwrap();
    assert_eq!(pane[2], "--settings");
    let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_taskman")).unwrap();
    let hook = settings["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
    assert_eq!(pane[4..6], ["--name", "ENG-1"]);
    assert_eq!(pane[6], "--append-system-prompt");
    assert!(pane[7].starts_with("This session is dedicated to ticket ENG-1."), "{}", pane[7]);
    let vars = env(&dir, 0);
    // The hook is this binary, told of its session on its command line: its status file, its
    // folder and project, its name, and which start of it this is.
    let started =
        |vars: &BTreeMap<String, String>| format!("--launch '{}'", vars["TASKMAN_LAUNCH"]);
    let folder = repo.display();
    let told = format!(
        "' --cwd '{folder}' --repo '{folder}' --name 'ENG-1' {} --cli 'Claude'",
        started(&vars)
    );
    let status = &vars["TASKMAN_STATUS_FILE"];
    assert_eq!(hook, format!("'{}' hook done --status '{status}{told}", exe.display()));
    assert_eq!(settings["env"]["TASKMAN_TICKET"], "ENG-1");
    assert_eq!(settings["env"]["TASKMAN_REPO"], repo.to_str().unwrap());
    for (k, _) in NESTED {
        assert_eq!(vars.get(k), None, "{k} reached the session");
    }
    let state = dir.join("state/taskman");
    let get = |k: &str| vars.get(k).map(String::as_str);
    assert_eq!(get("TASKMAN_TICKET"), Some("ENG-1"));
    assert_eq!(get("TASKMAN_REPO"), Some(repo.to_str().unwrap()));
    assert_eq!(get("TASKMAN_SESSION_NAME"), Some("ENG-1"));
    assert!(get("TASKMAN_STATUS_FILE").unwrap().starts_with(state.to_str().unwrap()));
    assert!(get("TASKMAN_STATUS_FILE").unwrap().ends_with("/ENG-1.json"));
    let bin = state.join("bin");
    assert!(get("PATH").unwrap().starts_with(&format!("{}:", bin.display())));
    assert_eq!(std::fs::canonicalize(bin.join("taskman")).unwrap(), exe);
    assert_eq!((get("TERM"), get("COLORTERM")), (Some("xterm-256color"), Some("truecolor")));
    assert_eq!(get("ACME_KEPT"), Some("1"), "the rest of the environment is passed on");
    for (k, v) in CONFIGURED {
        assert_eq!(get(k), Some(v), "{k} configures the CLI and must reach it");
    }
    assert_eq!(get("CLAUDE_CONFIG_DIR"), dir.join("claude-config").to_str());

    // Handed off: the CLI is asked to quit, the command that continues it copied, and a tmux
    // window offered, which runs that command with this binary and this state.
    tui.send(b"\x01t");
    tui.wait_text("Continue ENG-1 in a new tmux window?");
    let buffer = dir.join("tmux.buffer");
    tui.wait_until("nothing copied", || buffer.exists());
    assert_eq!(std::fs::read_to_string(&buffer).unwrap(), "taskman resume ENG-1");
    tui.send(b"\r");
    let window = dir.join("tmux.window");
    tui.wait_until("no tmux window opened", || window.exists());
    let window = fields(&window);
    assert_eq!(window[..5], ["new-window", "-n", "ENG-1", "-c", repo.to_str().unwrap()]);
    let line = format!("{} resume ENG-1", bin.join("taskman").display());
    assert_eq!(window.last(), Some(&line));
    for var in [
        format!("XDG_STATE_HOME={}", dir.join("state").display()),
        format!("TASKMAN_CONFIG={}", dir.join("config.json").display()),
        format!("CLAUDE_CONFIG_DIR={}", dir.join("claude-config").display()),
        "TASKMAN_NO_AUTOUPDATE=1".to_string(),
    ] {
        let at = window.iter().position(|a| *a == var);
        assert!(at.is_some_and(|i| window[i - 1] == "-e"), "{var} not passed: {window:?}");
    }
    tui.wait_text("ENG-1 is handed off");

    // `taskman resume` starts the same, from another shell in Claude Code.
    let mut resume = common::taskman(&dir);
    resume
        .args(["resume", "ENG-1"])
        .current_dir(&repo)
        .env("TASKMAN_CLAUDE", dir.join("claude"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"))
        .envs(NESTED[..SESSION_VARS].iter().copied())
        .envs(CONFIGURED)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let resume = resume.spawn().unwrap();
    let resumed = args(&tui, 1);
    let outside = env(&dir, 1);
    // The same arguments, but for which start it is, which its hooks are told.
    assert_ne!(started(&outside), started(&vars), "each start has an id of its own");
    let resumed: Vec<String> =
        resumed.iter().map(|a| a.replace(&started(&outside), &started(&vars))).collect();
    assert_eq!(resumed, pane, "resumed outside with other arguments");
    for k in ["TASKMAN_TICKET", "TASKMAN_REPO", "TASKMAN_SESSION_NAME", "TASKMAN_STATUS_FILE"] {
        assert_eq!(outside.get(k), vars.get(k), "{k}");
    }
    assert!(outside["PATH"].starts_with(&format!("{}:", bin.display())));
    for (k, _) in &NESTED[..SESSION_VARS] {
        assert_eq!(outside.get(*k), None, "{k} reached the session outside");
    }
    for (k, v) in CONFIGURED {
        assert_eq!(outside.get(k).map(String::as_str), Some(v), "{k} didn't reach it outside");
    }
    tui.wait_text("ENG-1 is running in another terminal");

    // It ends there: back in the pane with Enter, as it started.
    // SAFETY: sends a signal; no memory is involved.
    unsafe { libc::kill(pid(&dir, 1), libc::SIGTERM) };
    let out = resume.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("ENG-1 is back. Select it in taskman and press Enter"), "{said}");
    tui.wait_text("ENG-1 is back");
    tui.send(b"\r");
    let back: Vec<String> =
        args(&tui, 2).iter().map(|a| a.replace(&started(&env(&dir, 2)), &started(&vars))).collect();
    assert_ne!(started(&env(&dir, 2)), started(&vars), "each start has an id of its own");
    assert_eq!(back, pane, "brought back with other arguments");

    // Quit as a user would, so a coverage run counts what this binary ran.
    tui.send(b"\x01q");
    tui.wait_text("Quit taskman?");
    tui.send(b"\r");
    assert!(tui.wait_exit().success());
}

/// A relative `TASKMAN_CONFIG` or `CLAUDE_CONFIG_DIR` names a file in the folder taskman was
/// started in. Its session runs in another folder, so it gets the full path, the one taskman reads
/// itself; an empty `CODEX_HOME` stays empty.
#[test]
fn relative_config_paths_reach_a_session_in_full() {
    let dir = scratch_dir("launch-relative");
    let repo = fixture(&dir);
    let mut cmd = stubbed(&dir);
    cmd.current_dir(&dir)
        .env("TASKMAN_CLAUDE", recording_cli(&dir))
        .env("TASKMAN_CONFIG", "config.json")
        .env("CLAUDE_CONFIG_DIR", "claude-config")
        .env("CODEX_HOME", "");
    let mut tui = Tui::start("launch-relative", &dir, cmd, Duration::from_secs(60));

    // Resumed: taskman found the transcript in `claude-config` beside it, as before.
    let pane = args(&tui, 0);
    assert_eq!(pane[..2], ["--resume", SID]);
    let vars = env(&dir, 0);
    let here = std::fs::canonicalize(&dir).unwrap();
    assert_ne!(std::fs::canonicalize(&repo).unwrap(), here, "the session runs elsewhere");
    let get = |k: &str| vars.get(k).map(String::as_str);
    assert_eq!(get("TASKMAN_CONFIG"), here.join("config.json").to_str());
    assert_eq!(get("CLAUDE_CONFIG_DIR"), here.join("claude-config").to_str());
    assert_eq!(get("CODEX_HOME"), Some(""));
    tui.quit();
}

/// `taskman resume` starts the session in its worktree too, so the same goes for it: the paths
/// are made full from the folder it's run in, where it reads them itself.
#[test]
fn relative_config_paths_reach_a_resumed_session_in_full() {
    let dir = scratch_dir("launch-relative-resume");
    let repo = fixture(&dir);
    let mut cmd = common::taskman(&dir);
    cmd.args(["resume", "ENG-1"])
        .current_dir(&dir)
        .env("TASKMAN_CLAUDE", recording_cli(&dir))
        .env("TASKMAN_CONFIG", "config.json")
        .env("CLAUDE_CONFIG_DIR", "claude-config")
        .env("CODEX_HOME", "");
    let mut resume = Tui::start("launch-relative-resume", &dir, cmd, Duration::from_secs(60));

    // Resumed: it found the transcript in `claude-config` beside it, as before.
    let started = args(&resume, 0);
    assert_eq!(started[..2], ["--resume", SID]);
    let vars = env(&dir, 0);
    let here = std::fs::canonicalize(&dir).unwrap();
    assert_ne!(std::fs::canonicalize(&repo).unwrap(), here, "the session runs elsewhere");
    let get = |k: &str| vars.get(k).map(String::as_str);
    assert_eq!(get("TASKMAN_CONFIG"), here.join("config.json").to_str());
    assert_eq!(get("CLAUDE_CONFIG_DIR"), here.join("claude-config").to_str());
    assert_eq!(get("CODEX_HOME"), Some(""));

    // SAFETY: sends a signal; no memory is involved.
    unsafe { libc::kill(pid(&dir, 0), libc::SIGTERM) };
    resume.wait_text("ENG-1 is back");
    // It passes on how the CLI ended: by a signal, which has no exit code.
    assert_eq!(resume.wait_exit().code(), Some(1));
}

/// A CLI that isn't there doesn't pass for a session that ended: the pane says it didn't start
/// and what to do, and once it's installed Enter starts it.
#[test]
fn a_cli_that_cannot_start_says_so() {
    let dir = scratch_dir("launch-missing");
    fixture(&dir);
    let mut cmd = stubbed(&dir);
    // Looked for on PATH, which starts with the stub tools' folder. Without WSL's Windows folders
    // (`/mnt/c/...`): a CLI that isn't there is looked for in every folder on PATH, on the UI
    // thread before the first frame, and each of those is a call to the Windows side, which a
    // busy machine can hold up past this test's wait (docs/roadmap.md).
    let path = cmd.get_envs().find(|(k, _)| *k == "PATH").and_then(|(_, v)| v).map(PathBuf::from);
    let path = path
        .map(|p| p.into_os_string())
        .unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default());
    let kept: Vec<PathBuf> =
        std::env::split_paths(&path).filter(|p| !p.starts_with("/mnt/")).collect();
    cmd.env("PATH", std::env::join_paths(kept).unwrap());
    cmd.env("TASKMAN_CLAUDE", "acme-cli");
    let mut tui = Tui::start("launch-missing", &dir, cmd, Duration::from_secs(60));
    tui.wait_text("The Claude session for ENG-1 didn't start.");
    tui.wait_text("acme-cli isn't installed");
    assert!(!tui.text().contains("has ended"), "{}", tui.text());

    // cp, not std::fs::copy: a process another test starts meanwhile would inherit the file open
    // to write, and running it would fail ("Text file busy").
    let copied = std::process::Command::new("cp")
        .arg(dir.join("claude"))
        .arg(stub_tools(&dir).join("acme-cli"))
        .status()
        .unwrap();
    assert!(copied.success());
    tui.send(b"\r");
    tui.wait_text("stub ready for ENG-1");
    tui.quit();
}

/// Project acme as in `fixture`, on GitHub, naming `login` as its own gh account: `as_account_on`
/// on github.com.
fn as_account(dir: &Path, login: &str) -> PathBuf {
    as_account_on(dir, login, "github.com", "GH_TOKEN")
}

/// Project acme as in `fixture`, its remote on `host`, naming `login` as its own gh account, with
/// a gh logged into `you-work` only there (in the stub tools' folder), which gh takes from `var`;
/// and a CLI, `claude-as` (as `stubbed` writes its own `claude`), that records each start's
/// account (`account<N>`: `you-work` when it got you-work's token in `var`, `other` for another
/// token, `none` without one; never the token), the token variables it got (`vars<N>`, names
/// only), its arguments (`args<N>`) and `account<N>.pid`. Returns the repo.
fn as_account_on(dir: &Path, login: &str, host: &str, var: &str) -> PathBuf {
    let repo = fixture(dir);
    let remote = format!("git init -q && git remote add origin https://{host}/acme/web.git");
    common::sh(&repo, &remote);
    let tickets = dir.join("state/taskman/tickets.json");
    let mut saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&tickets).unwrap()).unwrap();
    saved["projects"][0]["github_account"] = login.into();
    std::fs::write(&tickets, saved.to_string()).unwrap();
    let gh = r#"#!/bin/sh
case "$*" in
  "auth token --hostname HOST --user you-work") echo gho_mock_work_token;;
  "auth token --hostname HOST --user "*)
    sleep 5; echo "no oauth token found for HOST account $6" >&2; exit 1;;
  *) echo "gh stub: no answer for $*" >&2; exit 1;;
esac
"#;
    script(&stub_tools(dir), "gh", &gh.replace("HOST", host));
    let cli = r#"#!/bin/sh
d='DIR'
n=$(ls "$d" | grep -c '^account[0-9]*$')
case "$VAR" in
  gho_mock_work_token) a=you-work;;
  '') a=none;;
  *) a=other;;
esac
for v in GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN; do
  eval "[ -n \"\${$v}\" ]" && echo "$v"
done > "$d/vars$n"
printf '%s\n' "$@" > "$d/args$n"
echo $$ > "$d/account$n.pid"
echo "$a" > "$d/account$n.part" && mv "$d/account$n.part" "$d/account$n"
echo "stub ready as $a"
exec sleep 300
"#;
    let cli = cli.replace("DIR", &dir.display().to_string()).replace("VAR", var);
    script(dir, "claude-as", &cli);
    repo
}

/// The token variables start `n` got, by name.
fn vars(dir: &Path, n: usize) -> Vec<String> {
    let got = std::fs::read_to_string(dir.join(format!("vars{n}"))).unwrap();
    got.lines().map(String::from).collect()
}

/// The files under the test's folder `secret` is in, its state, config and home included: all
/// but the stubs, which hold it to answer with.
fn leaked(dir: &Path, secret: &str) -> Vec<PathBuf> {
    let stubs = [stub_tools(dir).join("gh"), dir.join("claude-as")];
    let mut found = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(path),
                Ok(t) if t.is_file() && !stubs.contains(&path) => {
                    let bytes = std::fs::read(&path).unwrap_or_default();
                    if bytes.windows(secret.len()).any(|w| w == secret.as_bytes()) {
                        found.push(path);
                    }
                }
                _ => {}
            }
        }
    }
    found
}

/// The account start `n` recorded, once it has.
fn account(tui: &Tui, n: usize) -> String {
    let path = tui.dir.join(format!("account{n}"));
    tui.wait_until(&format!("start {n} not recorded"), || path.exists());
    std::fs::read_to_string(path).unwrap().trim().to_string()
}

/// A project's own gh account reaches its sessions as GH_TOKEN: in the pane, and through
/// `taskman resume`, over a GH_TOKEN of the terminal's own.
#[test]
fn a_projects_gh_account_reaches_its_sessions() {
    let dir = scratch_dir("launch-account");
    let repo = as_account(&dir, "you-work");
    let mut cmd = stubbed(&dir);
    cmd.env("TASKMAN_CLAUDE", dir.join("claude-as"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"))
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GH_TOKEN", "gho_mock_terminal_token");
    cmd.env("GITHUB_TOKEN", "gho_mock_terminal_token")
        .env("GH_ENTERPRISE_TOKEN", "gho_mock_terminal_token")
        .env_remove("GITHUB_ENTERPRISE_TOKEN");
    let mut tui = Tui::start("launch-account", &dir, cmd, Duration::from_secs(90));
    assert_eq!(account(&tui, 0), "you-work");
    tui.wait_text("stub ready as you-work");
    // gh takes GH_TOKEN first; the terminal's own variables stay, for tools that read only them.
    assert_eq!(vars(&dir, 0), ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN"]);

    tui.send(b"\x01t");
    tui.wait_text("ENG-1 is handed off");
    let mut resume = common::taskman(&dir);
    resume
        .args(["resume", "ENG-1"])
        .current_dir(&repo)
        .env("TASKMAN_CLAUDE", dir.join("claude-as"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"))
        .env("GH_TOKEN", "gho_mock_terminal_token")
        .env("GITHUB_TOKEN", "gho_mock_terminal_token")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let resume = resume.spawn().unwrap();
    assert_eq!(account(&tui, 1), "you-work");
    assert!(vars(&dir, 1).starts_with(&["GH_TOKEN".into(), "GITHUB_TOKEN".into()]));
    tui.wait_text("ENG-1 is running in another terminal");
    let pid: i32 =
        std::fs::read_to_string(dir.join("account1.pid")).unwrap().trim().parse().unwrap();
    // SAFETY: sends a signal; no memory is involved.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let out = resume.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("reading gh's token for you-work"), "{said}");
    assert!(!said.contains("without its gh account"), "{said}");
    assert!(!said.contains("gho_mock"), "{said}");
    tui.wait_text("ENG-1 is back");
    tui.quit();
    // The token went in the sessions' environment only: in no argument, and nowhere taskman
    // keeps anything.
    assert_eq!(leaked(&dir, "gho_mock_work_token"), Vec::<PathBuf>::new());
}

/// On a GitHub Enterprise Server host, the account's token goes in as GH_ENTERPRISE_TOKEN, which
/// gh takes over the terminal's GITHUB_ENTERPRISE_TOKEN; github.com's variable stays.
#[test]
fn a_projects_gh_account_on_an_enterprise_server_reaches_its_sessions() {
    let dir = scratch_dir("launch-account-enterprise");
    as_account_on(&dir, "you-work", "git.acme.test", "GH_ENTERPRISE_TOKEN");
    let mut cmd = stubbed(&dir);
    cmd.env("TASKMAN_CLAUDE", dir.join("claude-as"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"))
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GH_TOKEN", "gho_mock_terminal_token")
        .env("GITHUB_ENTERPRISE_TOKEN", "gho_mock_terminal_token")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_ENTERPRISE_TOKEN");
    let name = "launch-account-enterprise";
    let mut tui = Tui::start(name, &dir, cmd, Duration::from_secs(90));
    assert_eq!(account(&tui, 0), "you-work");
    let vars = vars(&dir, 0);
    assert_eq!(vars, ["GH_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]);
    tui.quit();
    assert_eq!(leaked(&dir, "gho_mock_work_token"), Vec::<PathBuf>::new());
}

/// A project whose own gh account gh isn't logged into still starts its sessions, without the
/// account, once gh answers however late, and says why.
#[test]
fn a_session_starts_without_a_gh_account_gh_isnt_logged_into() {
    let dir = scratch_dir("launch-account-gone");
    as_account(&dir, "you-gone");
    let mut cmd = stubbed(&dir);
    cmd.env("TASKMAN_CLAUDE", dir.join("claude-as"))
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"))
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env_remove("GH_TOKEN");
    let mut tui = Tui::start("launch-account-gone", &dir, cmd, Duration::from_secs(90));
    // gh takes its time: the pane says what the session waits for, then it starts anyway.
    tui.wait_text("Reading gh's token for you-gone");
    assert_eq!(account(&tui, 0), "none");
    // In the notices, which keep it whatever toast shows over it.
    tui.wait_text("stub ready as none");
    tui.send(b"\x01~");
    tui.wait_text("ENG-1 runs without its gh account: gh has no token for you-gone");
    // Any key closes it; one taskman reads alone, so the next isn't taken for Alt and that key.
    tui.send(b"x");
    tui.wait_for("the notices closed", |s| (!s.contents().contains("Notices")).then_some(()));
    tui.quit();
}

/// A CLI picked by folder, as a version manager or a relative path does: the one the session runs
/// is asked for its version, not the one where taskman was started. Updated, a restart straight
/// after gives the session the hooks the new one has.
#[test]
fn a_session_gets_the_hooks_of_the_cli_its_own_folder_runs() {
    let dir = scratch_dir("launch-version");
    let repo = fixture(&dir);
    let elsewhere = dir.join("elsewhere");
    let recording = std::fs::read_to_string(recording_cli(&dir)).unwrap();
    // `script` had it answer 2.1.355.
    let says = |folder: &Path, version: &str| {
        std::fs::create_dir_all(folder.join("tools")).unwrap();
        script(&folder.join("tools"), "claude", &recording.replace("2.1.355", version));
    };
    says(&elsewhere, "2.1.355");
    says(&repo, "2.1.60");
    let mut cmd = stubbed(&dir);
    cmd.current_dir(&elsewhere)
        .env("TASKMAN_CLAUDE", "./tools/claude")
        .env("CLAUDE_CONFIG_DIR", dir.join("claude-config"));
    let mut tui = Tui::start("launch-version", &dir, cmd, Duration::from_secs(90));
    let newer = |args: &[String]| args.iter().any(|a| a.contains("FileChanged"));
    assert!(!newer(&args(&tui, 0)), "given hooks its CLI doesn't know");
    tui.wait_text("stub ready");
    says(&repo, "2.1.355");
    tui.send(b"\x01R");
    assert!(newer(&args(&tui, 1)), "still given the old version's");
    tui.quit();
}

/// While the CLI is asked its version the pane says the session is starting, not that it ended.
#[test]
fn the_pane_says_its_starting_while_the_version_is_awaited() {
    let dir = scratch_dir("launch-slow-version");
    fixture(&dir);
    // First, as it writes a `claude` of its own in `dir`, which would replace the slow one.
    let mut cmd = stubbed(&dir);
    let cli = std::fs::read_to_string(recording_cli(&dir)).unwrap();
    // It answers once the test has seen the pane, or is given up on.
    let slow = "--version ] && { while [ ! -e 'DIR/go' ]; do sleep 0.1; done; echo";
    let slow = cli.replace("--version ] && { echo", &slow.replace("DIR", &dir.to_string_lossy()));
    assert_ne!(cli, slow);
    let claude = script(&dir, "claude", &slow);
    cmd.env("TASKMAN_CLAUDE", claude).env("CLAUDE_CONFIG_DIR", dir.join("claude-config"));
    let mut tui = Tui::start("launch-slow-version", &dir, cmd, Duration::from_secs(90));
    tui.wait_text("Starting the Claude session for ENG-1");
    std::fs::write(dir.join("go"), "").unwrap();
    tui.wait_text("stub ready");
    tui.quit();
}

/// Enter on a session that's back starts it however long its CLI takes to say its version, asked
/// before each start: the status poll meanwhile, every 300 ms, doesn't mark it back again.
#[test]
fn a_session_thats_back_starts_with_a_cli_slow_to_say_its_version() {
    let dir = scratch_dir("launch-slow-version");
    fixture(&dir);
    let start = |slow: bool| {
        let mut cmd = stubbed(&dir);
        let cli = recording_cli(&dir);
        if slow {
            // Several polls go by before it answers.
            let text = std::fs::read_to_string(&cli).unwrap();
            let text = text.replacen("= --version ] && {", "= --version ] && { sleep 1;", 1);
            assert!(text.contains("sleep 1;"));
            script(&dir, "claude", &text);
        }
        cmd.env("TASKMAN_CLAUDE", &cli).env("CLAUDE_CONFIG_DIR", dir.join("claude-config"));
        Tui::start("launch-slow-version", &dir, cmd, Duration::from_secs(60))
    };
    let mut tui = start(false);
    args(&tui, 0);
    tui.wait_text("stub ready");
    tui.send(b"\x01t");
    tui.wait_text("ENG-1 is handed off");
    tui.quit();

    let mut tui = start(true);
    tui.wait_text("ENG-1 is back");
    tui.send(b"\r");
    assert_eq!(args(&tui, 1)[..2], ["--resume", SID]);
    tui.wait_text("stub ready");
    tui.quit();
}
