//! Sandboxed sessions as the real binary sees them.

mod common;

use common::{project, scratch_dir, taskman};
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::process::Stdio;
#[cfg(target_os = "linux")]
use std::time::Duration;

/// What `taskman resume ENG-1` says on its way out.
fn resume(dir: &Path) -> (Option<i32>, String) {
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

/// `taskman resume` starts no ordinary session in a sandboxed ticket's clone, or in a folder
/// inside one: its CLI would run the clone's git hooks and settings, which its session wrote, on
/// the host.
#[test]
fn an_ordinary_session_is_not_resumed_in_a_clone() {
    let dir = scratch_dir("resume-in-clone");
    let repo = project(&dir, &["ENG-1"]);
    let clone = dir.join("clones/ENG-2");
    std::fs::create_dir_all(clone.join("src")).unwrap();
    let path = dir.join("state/taskman/tickets.json");
    let mut saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    saved["format"] = 2.into();
    saved["clones"] = serde_json::json!([{
        "id": "0123456789abcdef", "owner": { "repo": repo, "key": "ENG-2" },
        "path": clone, "real": clone, "token": "fedcba9876543210", "branch": "eng-2",
        "default": "main", "stage": "ready",
    }]);
    for cwd in [clone.clone(), clone.join("src")] {
        saved["tickets"][0]["cwd"] = serde_json::json!(cwd);
        saved["tickets"][0]["session_id"] = "11111111-2222-3333-4444-555555555555".into();
        std::fs::write(&path, saved.to_string()).unwrap();
        let (code, said) = resume(&dir);
        assert_eq!(code, Some(1), "{said}");
        assert!(said.contains("is ENG-2's sandboxed clone, where only its sandboxed"), "{said}");
    }
}

/// Whether bubblewrap runs here: the sandboxed start needs it. Skipped with a note where it
/// doesn't, and failed on CI, which has it (as the jail's unit tests are).
#[cfg(target_os = "linux")]
fn has_bwrap() -> bool {
    let ok = std::process::Command::new("bwrap")
        .args(["--ro-bind", "/", "/", "--unshare-user", "true"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !ok && std::env::var_os("CI").is_some() {
        panic!("bubblewrap doesn't run on this CI runner");
    }
    if !ok {
        eprintln!("skipped: this test needs bubblewrap, able to make its namespaces");
    }
    ok
}

/// ENG-1's rows of the sidebar, which is 30 columns wide on the test terminal.
#[cfg(target_os = "linux")]
fn sidebar_row(tui: &common::Tui) -> String {
    let text = tui.text();
    let rows: Vec<String> = text.lines().map(|l| l.chars().take(30).collect()).collect();
    let at = rows.iter().position(|r| r.contains("ENG-1")).unwrap_or(rows.len());
    rows[at..].iter().take(2).cloned().collect()
}

/// The CLI a sandboxed session runs, a program (`elf_stub`): Claude Code's version when asked;
/// else, in its cage, it notes what it sees of the host's (the home's `.ssh`, the project's
/// checkout) in its clone, commits there and asks for a permission, through the hook its settings name for that. Once the test
/// writes `end-the-turn` in the clone, it runs its Stop hook, as Claude Code would at a turn's
/// end. Then it waits.
#[cfg(target_os = "linux")]
fn caged_cli(dir: &Path, repo: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
[ "$1" = --version ] && { echo "2.1.347 (Claude Code)"; exit 0; }
named() {
  e=$1; shift
  perl -e 'my $e = shift; my $s = ""; while (@ARGV) { if (shift eq "--settings") { $s = shift; last } } if ($s =~ /"\Q$e\E":.*?"command":"((?:[^"\\]|\\.)*)"/s) { my $c = $1; $c =~ s/\\(.)/$1/g; print $c }' "$e" "$@"
}
stopped=$(named Stop "$@"); asking=$(named PermissionRequest "$@")
{
  [ -e "$HOME/.ssh" ] && echo "ssh shown" || echo "ssh hidden"
  [ -e 'REPO' ] && echo "checkout shown" || echo "checkout hidden"
} > seen.part && mv seen.part cage-seen
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
git commit -q --allow-empty -m "made in the cage"
echo "the caged stub committed"
printf '{"hook_event_name":"PermissionRequest","tool_name":"Bash","session_id":"s1"}' | sh -c "$asking"
i=0; while [ ! -e end-the-turn ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i + 1)); done
printf '{"hook_event_name":"Stop","session_id":"s1"}' | sh -c "$stopped"
echo "the caged stub ran"
while :; do sleep 0.1; done
"#;
    elf_stub(dir, &text.replace("REPO", &repo.display().to_string()))
}

/// A program, `dir/cli/claude`, that runs `script` with `/bin/sh`, given its arguments: a stand-in
/// CLI the preflight takes, as it takes a program and no script (S1). Built with rustc, which the
/// tests have.
#[cfg(target_os = "linux")]
fn elf_stub(dir: &Path, script: &str) -> PathBuf {
    let bin = dir.join("cli");
    std::fs::create_dir_all(&bin).unwrap();
    let source = bin.join("claude.rs");
    let main = format!(
        "use std::os::unix::process::CommandExt;\n\
         fn main() {{\n\
             let e = std::process::Command::new(\"/bin/sh\").arg(\"-c\").arg({script:?})\n\
                 .arg(\"claude\").args(std::env::args_os().skip(1)).exec();\n\
             eprintln!(\"{{e}}\");\n\
             std::process::exit(1)\n\
         }}\n"
    );
    std::fs::write(&source, main).unwrap();
    let out = bin.join("claude");
    let built = std::process::Command::new("rustc")
        .args(["--edition", "2021", "-C", "debuginfo=0", "-o"])
        .arg(&out)
        .arg(&source)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    out
}

/// A sandboxed project `acme` with no tickets, in a scratch folder outside `/tmp` and `/dev`, which
/// the cage covers with its own (so it's the cage's allow-list that keeps the home and checkout
/// out of it): its repository, a home with a `.ssh` key, and the config file in a folder of its
/// own. None where bubblewrap doesn't run.
#[cfg(target_os = "linux")]
struct Sandboxed {
    dir: common::Scratch,
    repo: PathBuf,
    state: PathBuf,
    config: PathBuf,
}

#[cfg(target_os = "linux")]
impl Sandboxed {
    fn new(name: &str) -> Option<Sandboxed> {
        let dir = common::scratch_dir_in(Path::new("/var/tmp"), name);
        if !has_bwrap() {
            return None;
        }
        assert!(!dir.starts_with("/tmp") && !dir.starts_with("/dev"), "{}", dir.display());
        // In a folder of its own: the clone goes beside it, and no one else may change a folder
        // on the way to one (`clone::safe_path`), whatever the umask.
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        for private in [&*dir, &src] {
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
            std::fs::set_permissions(private, mode).unwrap();
        }
        let repo = common::acme(&src);
        std::fs::create_dir_all(repo.join("workplan/todo")).unwrap();
        std::fs::write(repo.join("workplan/todo/ENG-1-test.md"), "# ENG-1 test\n").unwrap();
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/id_ed25519"), "a key").unwrap();
        let state = dir.join("state/taskman");
        std::fs::create_dir_all(&state).unwrap();
        let saved = serde_json::json!({
            "format": 2,
            "projects": [{
                "name": "acme",
                "repo": repo,
                "sandboxed": true,
                "tracker": {"provider": "local", "site": "workplan", "key": "ENG"},
            }],
            "tickets": [],
        });
        std::fs::write(state.join("tickets.json"), saved.to_string()).unwrap();
        // The sandbox's proxy, which the preflight looks for; the stub CLI never runs it.
        common::script(&common::stub_tools(&dir), "socat", "#!/bin/sh\nexit 1\n");
        // The config's folder is one no clone may be in or around (`clone::private_folders`),
        // and the scratch folder holds the clone.
        let config = dir.join("config/config.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        Some(Sandboxed { dir, repo, state, config })
    }

    /// taskman on it, its sessions running `cli`.
    fn taskman(&self, cli: &Path) -> std::process::Command {
        let mut cmd = taskman(&self.dir);
        cmd.env("TASKMAN_CLAUDE", cli).env("TASKMAN_CONFIG", &self.config);
        cmd
    }

    /// Adds ENG-1 as an agent adds one: the TUI makes its clone, then starts its session there.
    fn add(&self) {
        let added = taskman(&self.dir)
            .args(["add", "ENG-1"])
            .env("TASKMAN_CONFIG", &self.config)
            .current_dir(&self.repo)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(added.status.success(), "{}", String::from_utf8_lossy(&added.stderr));
    }

    /// ENG-1's clone, as tickets.json records it: its folder and branch.
    fn clone(&self) -> (PathBuf, String) {
        let text = std::fs::read_to_string(self.state.join("tickets.json")).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
        let clone = PathBuf::from(saved["clones"][0]["path"].as_str().unwrap());
        (clone, saved["clones"][0]["branch"].as_str().unwrap().to_string())
    }
}

/// A sandboxed ticket's session, started through the TUI, runs its CLI in its cage, in a clone of
/// its own: the home's `.ssh` and the project's checkout aren't there. What its Stop hook writes,
/// which is only its outbox, reaches the TUI as a turn's end, which fetches its branch into the
/// project: the commit it made in the cage is there, and wasn't before. The test's folders are
/// outside `/tmp` and `/dev`, which the cage covers with its own, so it's the cage's allow-list
/// that keeps the home and checkout out of it.
#[cfg(target_os = "linux")]
#[test]
fn a_sandboxed_session_runs_in_its_cage_and_its_turn_reaches_the_tui() {
    let Some(sb) = Sandboxed::new("sandbox-start") else { return };
    let (dir, repo) = (&sb.dir, &sb.repo);
    let cmd = sb.taskman(&caged_cli(dir, repo));
    let mut tui = common::Tui::start("sandbox-start", dir, cmd, Duration::from_secs(120));
    tui.wait_text("acme");
    sb.add();
    tui.wait_text("ENG-1");
    tui.wait_until("the session didn't start in its cage", || {
        tui.text().contains("the caged stub committed")
    });
    let (clone, branch) = sb.clone();
    assert_ne!(&clone, repo);
    let seen = std::fs::read_to_string(clone.join("cage-seen")).unwrap();
    assert_eq!(seen, "ssh hidden\ncheckout hidden\n");
    let log = || {
        let out = std::process::Command::new("git")
            .args(["-C", &repo.display().to_string(), "log", "--format=%s", &branch, "--"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // Nothing fetches it before the turn ends: the TUI has read the outbox since the commit once
    // it shows the session asking, which the stub wrote after committing.
    tui.wait_until("the session's ask didn't show", || sidebar_row(&tui).contains('▲'));
    assert!(!log().contains("made in the cage"), "fetched before the turn ended");
    // The turn's end, from the outbox: its branch fetched into the project.
    std::fs::write(clone.join("end-the-turn"), "").unwrap();
    tui.wait_text("the caged stub ran");
    tui.wait_until("the turn's commit wasn't fetched", || log().contains("made in the cage"));
    tui.quit();
}

/// A bubblewrap without `--ro-bind-fd`, which the cage binds the config folder's entries by,
/// refuses a sandboxed start, saying what to do, and the CLI never runs. The clone is made, and a
/// session run, with the real one first, through a stand-in that passes everything on; then the
/// stand-in leaves the option out of its help, as an older bubblewrap's lacks it.
#[cfg(target_os = "linux")]
#[test]
fn a_bubblewrap_without_what_the_cage_needs_refuses_the_start() {
    let Some(sb) = Sandboxed::new("sandbox-old-bwrap") else { return };
    let dir = &sb.dir;
    let out = std::process::Command::new("sh").args(["-c", "command -v bwrap"]).output().unwrap();
    let real = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let tools = common::stub_tools(dir);
    common::script(&tools, "bwrap", &format!("#!/bin/sh\nexec '{real}' \"$@\"\n"));
    let cli = elf_stub(
        dir,
        "[ \"$1\" = --version ] && { echo \"2.1.347 (Claude Code)\"; exit 0; }\n\
         echo ran >> runs\necho \"the stub ran\"\nwhile :; do sleep 0.1; done\n",
    );
    let mut tui =
        common::Tui::start("sandbox-old-bwrap", dir, sb.taskman(&cli), Duration::from_secs(120));
    tui.wait_text("acme");
    sb.add();
    tui.wait_text("the stub ran");
    tui.quit();
    let runs = sb.clone().0.join("runs");
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "ran\n");
    common::script(
        &tools,
        "bwrap",
        &format!(
            "#!/bin/sh\n[ \"$1\" = --help ] && {{ '{real}' --help 2>&1 | grep -v -- --ro-bind-fd; \
             exit 0; }}\nexec '{real}' \"$@\"\n"
        ),
    );
    let mut tui =
        common::Tui::start("sandbox-old-bwrap", dir, sb.taskman(&cli), Duration::from_secs(120));
    tui.wait_text("ENG-1");
    tui.wait_text("Sandbox: sandboxed sessions run in taskman's jail");
    tui.wait_text("bubblewrap here lacks --ro-bind-fd");
    tui.wait_text("or turn Sandbox off for this project");
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "ran\n", "the CLI ran");
    tui.quit();
}
