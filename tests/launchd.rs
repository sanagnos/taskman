//! The background service on macOS (`TASKMAN_TEST_MANAGER=launchd`), against a stub of launchctl
//! that keeps a fake launchd's state in files, so it runs on Linux too and never reaches a Mac's
//! own launchd. Install writes taskman's LaunchAgent and loads it into the login session, or
//! refuses with nobody logged in at the Mac; status says what launchd and the supervisor's record
//! say; uninstall unloads and removes it; attach loads it again to start it. None of them touches
//! an agent taskman didn't write. The supervisor counts its own starts, as launchd has no limit:
//! a failure, however early, is counted, and the sixth start in ten minutes gives up.

mod common;

use common::{scratch_dir, script, taskman};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

const LABEL: &str = "io.github.sanagnos.taskman";

/// A fake launchd in `dir/ld`: `nogui` for nobody logged in at the Mac, `loaded` while the agent
/// is, `refuse` for a bootstrap that fails (the agent turned off in Login Items), `start-stops`
/// for a supervisor that gives up as it starts and `never-starts` for an agent launchd loads but
/// doesn't start. Loading starts the service: its tmux session is there (`session`), and a
/// stand-in for its taskman holds the state (`fake_service_taskman`). Every call goes to
/// `dir/calls`, a line each. Returns the agent's file.
fn fake_launchd(dir: &Path) -> PathBuf {
    let ld = dir.join("ld");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&ld).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let calls = dir.join("calls");
    let stopped = dir.join("state/taskman/service-stopped");
    let serving = common::fake_service_taskman(&dir.join("ld"), &dir.join("state/taskman"));
    let (ld, calls, stopped) = (ld.display(), calls.display(), stopped.display());
    script(
        &bin,
        "launchctl",
        &format!(
            r#"#!/bin/sh
echo "launchctl $*" >> '{calls}'
{serving}
gui() {{
  if [ -e '{ld}/nogui' ]; then
    echo "Could not find domain for port identifier: 0x0" >&2; exit 113
  fi
}}
case "$1 $2" in
  "print gui/"*/{LABEL})
    gui
    [ -e '{ld}/loaded' ] || {{ echo "Could not find service \"{LABEL}\" in domain" >&2; exit 113; }}
    echo "{LABEL} = {{ state = running }}" ;;
  "print gui/"*) gui; echo "gui/501 = {{ type = login }}" ;;
  "enable gui/"*) gui ;;
  "bootstrap gui/"*)
    gui
    if [ -e '{ld}/refuse' ]; then echo "Bootstrap failed: 5: Input/output error" >&2; exit 5; fi
    touch '{ld}/loaded'; cp "$3" '{ld}/bootstrapped'
    if [ -e '{ld}/never-starts' ]; then
      :
    elif [ -e '{ld}/start-stops' ]; then
      mkdir -p "$(dirname '{stopped}')"
      printf 'gave-up\nit was started 5 times in 10 minutes\n' > '{stopped}'
    else
      touch '{ld}/session'; serve
    fi ;;
  "bootout gui/"*)
    gui
    [ -e '{ld}/loaded' ] || {{ echo "Boot-out failed: 3: No such process" >&2; exit 3; }}
    rm -f '{ld}/loaded' '{ld}/session'; unserve ;;
  *) echo "Unrecognized subcommand: $1" >&2; exit 64 ;;
esac
"#
        ),
    );
    script(
        &bin,
        "tmux",
        &format!(
            r#"#!/bin/sh
[ "$*" = -V ] && {{ echo 'tmux 3.4'; exit 0; }}
echo "tmux $*" >> '{calls}'
{serving}
case "$*" in
  "-S "*" has-session -t taskman"|"-S "*" list-sessions") [ -e '{ld}/session' ] ;;
  "-S "*" kill-server") rm -f '{ld}/session'; unserve ;;
  "-N -S "*" attach-session -t taskman") echo "attached" ;;
  *) exit 1 ;;
esac
"#
        ),
    );
    agent_file(dir)
}

/// The service's taskman and its tmux session gone, the agent still loaded.
fn ended(dir: &Path) {
    std::fs::remove_file(dir.join("ld/session")).unwrap();
    common::unserve(&dir.join("ld"));
}

fn agent_file(dir: &Path) -> PathBuf {
    dir.join(format!("home/Library/LaunchAgents/{LABEL}.plist"))
}

fn launchd(dir: &Path) -> Command {
    let mut cmd = taskman(dir);
    cmd.env("TASKMAN_TEST_MANAGER", "launchd").env_remove("TMUX");
    cmd.env("TASKMAN_TEST_ATTACH_WAIT_MS", "3000");
    cmd
}

fn service(dir: &Path, args: &[&str]) -> Output {
    launchd(dir).arg("service").args(args).output().unwrap()
}

fn attach(dir: &Path) -> Output {
    launchd(dir).arg("attach").output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The calls that change something or attach, without the looks (`print`, `has-session`).
fn acts(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("calls")).unwrap_or_default();
    let looking = |c: &str| c.contains(" print ") || c.contains("has-session");
    let sock = sock(dir).display().to_string();
    text.lines().filter(|c| !looking(c)).map(|c| uid_free(&c.replace(&sock, "SOCK"))).collect()
}

/// The service's tmux socket, as taskman reckons it in a test: in the stand-in for /tmp
/// (`TASKMAN_TEST_TMUX_TMP`), named as a development build names it.
fn sock(dir: &Path) -> PathBuf {
    // By its real path once it's there, as taskman takes it (/var is /private/var on a Mac).
    let tmp = dir.join("tmp");
    let tmp = std::fs::canonicalize(&tmp).unwrap_or(tmp);
    // SAFETY: getuid reads no memory and can't fail.
    tmp.join(format!("tmux-{}/taskman-dev", unsafe { libc::getuid() }))
}

/// A call with the user's id in its domain made `UID`, the same for every tester.
fn uid_free(call: &str) -> String {
    // SAFETY: getuid reads no memory and can't fail.
    let uid = unsafe { libc::getuid() };
    call.replace(&format!("gui/{uid}"), "gui/UID")
}

/// The agent installed and running, its calls so far forgotten.
fn installed(dir: &Path) {
    fake_launchd(dir);
    let out = service(dir, &["install"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    std::fs::remove_file(dir.join("calls")).unwrap();
}

/// A file in the state folder, which is made if it isn't there yet.
fn state_file(dir: &Path, name: &str) -> PathBuf {
    let state = dir.join("state/taskman");
    std::fs::create_dir_all(&state).unwrap();
    state.join(name)
}

#[test]
fn install_writes_the_agent_and_loads_it() {
    let dir = scratch_dir("launchd-install");
    let file = fake_launchd(&dir);
    let out = service(&dir, &["install"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let said = stdout(&out);
    assert!(said.contains("Installed: taskman runs in the background, in tmux."), "{said}");
    assert!(said.contains("Background Items Added"), "{said}");
    let agent = std::fs::read_to_string(&file).unwrap();
    assert!(agent.contains(&format!("<string>{LABEL}</string>")), "{agent}");
    // taskman itself is the program, so macOS names it, going on through the login shell.
    assert!(
        agent.contains(
            "<string>service</string>\n\t\t<string>run</string>\n\t\t<string>--login-shell</string>"
        ),
        "{agent}"
    );
    // What launchd loaded is the file install wrote.
    assert_eq!(std::fs::read_to_string(dir.join("ld/bootstrapped")).unwrap(), agent);
    assert!(dir.join("home/Library/Logs/taskman").is_dir());
    let file = file.display().to_string();
    assert_eq!(
        acts(&dir),
        [
            format!("launchctl enable gui/UID/{LABEL}"),
            format!("launchctl bootstrap gui/UID {file}"),
        ]
    );
}

#[test]
fn install_records_the_locale() {
    use std::os::unix::ffi::OsStrExt;
    let dir = scratch_dir("launchd-locale");
    let file = fake_launchd(&dir);
    // A variable that isn't UTF-8 among the shell's, which `env::vars` would panic on.
    let junk = std::ffi::OsStr::from_bytes(b"a\xffb");
    let out = launchd(&dir)
        .env("LANG", "en_GB.UTF-8")
        .env("TASKMAN_TEST_JUNK", junk)
        .args(["service", "install"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let agent = std::fs::read_to_string(&file).unwrap();
    let lang = "\t\t<key>LANG</key>\n\t\t<string>en_GB.UTF-8</string>\n";
    assert!(agent.contains("<key>EnvironmentVariables</key>") && agent.contains(lang), "{agent}");
}

#[test]
fn says_when_its_program_is_gone() {
    let dir = scratch_dir("launchd-gone");
    installed(&dir);
    let file = agent_file(&dir);
    let exe = env!("CARGO_BIN_EXE_taskman");
    let agent = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, agent.replace(exe, "/nonexistent/taskman")).unwrap();
    // Still running, started before it went: running, and attached to.
    let out = service(&dir, &["status"]);
    assert_eq!(stdout(&out).lines().next(), Some("running"));
    assert!(stdout(&out).contains("so it won't start again once it stops:"), "{}", stdout(&out));
    assert!(attach(&dir).status.success());
    ended(&dir);
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(3));
    let said = stdout(&out);
    assert!(said.starts_with("stopped: taskman isn't at /nonexistent/taskman any more"), "{said}");
    let out = attach(&dir);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("can't start: taskman isn't at"), "{}", stderr(&out));
}

#[test]
fn says_when_launchd_doesnt_start_it() {
    let dir = scratch_dir("launchd-never");
    fake_launchd(&dir);
    std::fs::write(dir.join("ld/never-starts"), "").unwrap();
    let out = service(&dir, &["install"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = service(&dir, &["status"]);
    assert_eq!(stdout(&out).lines().next(), Some("starting"));
    // A while later, with no start since the load.
    let at = std::fs::read_to_string(state_file(&dir, "service-loaded")).unwrap();
    let earlier = at.trim().parse::<i64>().unwrap() - 60;
    std::fs::write(state_file(&dir, "service-loaded"), earlier.to_string()).unwrap();
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(3));
    let said = stdout(&out);
    assert!(said.starts_with("stopped: launchd has it loaded but hasn't started it"), "{said}");
    assert!(said.contains("Login Items & Extensions"), "{said}");

    // A crash, then no start again: restarting, then not, a while after.
    let record = state_file(&dir, "service-stopped");
    std::fs::write(&record, "failed\nit crashed\n").unwrap();
    let out = service(&dir, &["status"]);
    assert_eq!(stdout(&out).lines().next(), Some("restarting after a crash, in 10s or less"));
    let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(&record).unwrap().set_modified(earlier).unwrap();
    let out = service(&dir, &["status"]);
    let said = stdout(&out);
    assert!(said.starts_with("stopped: launchd has it loaded but hasn't started it"), "{said}");
}

#[test]
fn install_needs_someone_logged_in_at_the_mac() {
    let dir = scratch_dir("launchd-nogui");
    let file = fake_launchd(&dir);
    std::fs::write(dir.join("ld/nogui"), "").unwrap();
    let out = service(&dir, &["install"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(stderr(&out).contains("automatic login"), "{}", stderr(&out));
    assert!(!file.exists());
    assert_eq!(acts(&dir), Vec::<String>::new());
}

#[test]
fn a_reinstall_loads_the_agent_again_unless_it_runs() {
    let dir = scratch_dir("launchd-reinstall");
    installed(&dir);
    // Running: the change waits for its next start.
    let out = service(&dir, &["install"]);
    assert!(stdout(&out).contains("Installed again."), "{}", stdout(&out));
    assert_eq!(acts(&dir), Vec::<String>::new());
    // Loaded with nothing running, after a quit: loaded again, so launchd reads the new file.
    ended(&dir);
    std::fs::write(state_file(&dir, "service-stopped"), "quit\n").unwrap();
    let out = service(&dir, &["install"]);
    assert!(stdout(&out).contains("Installed: "), "{}", stdout(&out));
    let file = agent_file(&dir).display().to_string();
    assert_eq!(
        acts(&dir),
        [
            format!("launchctl bootout gui/UID/{LABEL}"),
            format!("launchctl enable gui/UID/{LABEL}"),
            format!("launchctl bootstrap gui/UID {file}"),
        ]
    );
    assert!(!state_file(&dir, "service-stopped").exists());
}

#[test]
fn a_refused_load_says_where_to_allow_it() {
    let dir = scratch_dir("launchd-refused");
    fake_launchd(&dir);
    std::fs::write(dir.join("ld/refuse"), "").unwrap();
    let out = service(&dir, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("Login Items & Extensions"), "{}", stderr(&out));
}

#[test]
fn status_says_what_launchd_and_the_supervisor_say() {
    let dir = scratch_dir("launchd-status");
    fake_launchd(&dir);
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(stdout(&out), "not installed: taskman service install sets it up\n");

    installed(&dir);
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let said = stdout(&out);
    assert!(said.starts_with("running\nRuns while you're logged in to this Mac"), "{said}");
    assert!(said.contains("PATH: recorded when you installed"), "{said}");

    // Stopped, as the supervisor's record says.
    ended(&dir);
    let record = state_file(&dir, "service-stopped");
    for (text, line) in [
        ("quit\n", "stopped: taskman was quit; taskman attach starts it again"),
        (
            "gave-up\nit was started 5 times in 10 minutes, so taskman stopped starting it\n",
            "stopped: it was started 5 times in 10 minutes, so taskman stopped starting it. \
             ~/Library/Logs/taskman/service.log says why; taskman attach starts it again",
        ),
        (
            "forced\n",
            "stopped by force after 40s: taskman didn't quit in time. \
             ~/Library/Logs/taskman/service.log says why; taskman attach starts it again",
        ),
        // A failure, which launchd follows with a start.
        ("failed\ncouldn't start:\n\x1b[2Jbad\n", "restarting after a crash, in 10s or less"),
    ] {
        std::fs::write(&record, text).unwrap();
        let out = service(&dir, &["status"]);
        assert_eq!(stdout(&out).lines().next(), Some(line), "{text:?}");
        assert_eq!(out.status.code(), Some(3));
    }

    // Unloaded (launchctl bootout by hand) and, over ssh, with nobody logged in at the Mac.
    std::fs::remove_file(dir.join("ld/loaded")).unwrap();
    let out = service(&dir, &["status"]);
    assert!(stdout(&out).starts_with("stopped: installed, but launchd hasn't loaded it"));
    std::fs::write(dir.join("ld/nogui"), "").unwrap();
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stdout(&out).starts_with("stopped: it runs while you're logged in at this Mac, and"));
}

#[test]
fn uninstall_unloads_and_removes_the_agent() {
    let dir = scratch_dir("launchd-uninstall");
    installed(&dir);
    std::fs::write(state_file(&dir, "service-starts"), "1\n").unwrap();
    std::fs::write(state_file(&dir, "service-stopped"), "quit\n").unwrap();
    std::fs::write(dir.join("home/Library/Logs/taskman/service.log"), "").unwrap();
    let out = service(&dir, &["uninstall"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let said = stdout(&out);
    assert!(said.contains("Removed the taskman service."), "{said}");
    assert!(said.contains("Its log stays at ~/Library/Logs/taskman/service.log."), "{said}");
    // Then a look for a tmux server a killed supervisor left.
    assert_eq!(
        acts(&dir),
        [format!("launchctl bootout gui/UID/{LABEL}"), "tmux -S SOCK list-sessions".into()]
    );
    assert!(!agent_file(&dir).exists());
    assert!(!state_file(&dir, "service-starts").exists());
    assert!(!state_file(&dir, "service-stopped").exists());

    let out = service(&dir, &["uninstall"]);
    assert_eq!(stdout(&out), "The taskman service isn't installed.\n");
}

#[test]
fn uninstall_with_nobody_logged_in_removes_the_file() {
    let dir = scratch_dir("launchd-uninstall-nogui");
    installed(&dir);
    // Logged out: launchd unloaded the agent, and its supervisor stopped its tmux.
    for gone in ["loaded", "session"] {
        std::fs::remove_file(dir.join("ld").join(gone)).unwrap();
    }
    std::fs::write(dir.join("ld/nogui"), "").unwrap();
    let out = service(&dir, &["uninstall"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!agent_file(&dir).exists());
    assert_eq!(acts(&dir), ["tmux -S SOCK list-sessions"]);
}

#[test]
fn leaves_an_agent_taskman_didnt_write_alone() {
    let dir = scratch_dir("launchd-foreign");
    let file = fake_launchd(&dir);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let own = "<?xml version=\"1.0\"?>\n<plist version=\"1.0\"><dict/></plist>\n";
    std::fs::write(&file, own).unwrap();
    for args in [&["install"][..], &["uninstall"], &["status"]] {
        let out = service(&dir, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", stdout(&out));
        assert!(stderr(&out).contains("isn't an agent taskman made"), "{args:?}: {}", stderr(&out));
    }
    let out = attach(&dir);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), own);
    assert_eq!(acts(&dir), Vec::<String>::new());
}

#[test]
fn attach_attaches_to_the_running_service() {
    let dir = scratch_dir("launchd-attach");
    installed(&dir);
    let out = attach(&dir);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "attached\n");
    assert_eq!(acts(&dir), ["tmux -N -S SOCK attach-session -t taskman"]);
}

#[test]
fn attach_loads_a_stopped_service_again_forgetting_its_starts() {
    let dir = scratch_dir("launchd-attach-stopped");
    installed(&dir);
    ended(&dir);
    let why = "it was started 5 times in 10 minutes, so taskman stopped starting it";
    std::fs::write(state_file(&dir, "service-stopped"), format!("gave-up\n{why}\n")).unwrap();
    std::fs::write(state_file(&dir, "service-starts"), "1\n2\n3\n4\n5\n").unwrap();
    let out = attach(&dir);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "Started taskman in the background.\nattached\n");
    let file = agent_file(&dir).display().to_string();
    assert_eq!(
        acts(&dir),
        [
            format!("launchctl bootout gui/UID/{LABEL}"),
            format!("launchctl enable gui/UID/{LABEL}"),
            format!("launchctl bootstrap gui/UID {file}"),
            "tmux -N -S SOCK attach-session -t taskman".into(),
        ]
    );
    assert!(!state_file(&dir, "service-starts").exists());
    assert!(!state_file(&dir, "service-stopped").exists());
}

#[test]
fn attach_says_when_the_service_stops_as_it_starts() {
    let dir = scratch_dir("launchd-attach-stops");
    installed(&dir);
    ended(&dir);
    std::fs::write(state_file(&dir, "service-stopped"), "quit\n").unwrap();
    std::fs::write(dir.join("ld/start-stops"), "").unwrap();
    let out = attach(&dir);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    let said = stderr(&out);
    assert!(said.contains("stopped as it started: stopped: it was started 5 times"), "{said}");
    assert!(!acts(&dir).iter().any(|c| c.contains("attach-session")));
}

#[test]
fn attach_without_the_agent_says_how_to_set_it_up() {
    let dir = scratch_dir("launchd-attach-none");
    fake_launchd(&dir);
    let out = attach(&dir);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("taskman service install"), "{}", stderr(&out));
    assert_eq!(acts(&dir), Vec::<String>::new());
}

#[test]
fn inside_the_service_is_told_by_the_supervisors_variable() {
    let dir = scratch_dir("launchd-inside");
    installed(&dir);
    // A process whose words are the supervisor's: `taskman service run`. In a group of its own,
    // with no pipe of the test's, so its sleep goes with it.
    let supervisor = Group(
        Command::new("sh")
            .args(["-c", "sleep 30; :", "taskman", "service", "run"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let pid = supervisor.0.id().to_string();
    let out = launchd(&dir)
        .env("TASKMAN_SERVICE_SUPERVISOR", &pid)
        .args(["service", "uninstall"])
        .output()
        .unwrap();
    drop(supervisor);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(stderr(&out).contains("inside"), "{}", stderr(&out));
    assert!(agent_file(&dir).exists());

    // The variable left over, its process gone: not inside.
    let out = launchd(&dir)
        .env("TASKMAN_SERVICE_SUPERVISOR", &pid)
        .args(["service", "uninstall"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!agent_file(&dir).exists());
}

/// A child that leads a process group of its own: the group is killed and the child waited for
/// as it's dropped, however the test ends, so nothing it started is left behind.
struct Group(Child);

impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: kill sends a signal and touches no memory. The child isn't waited for yet, so
        // its pid, and the group's, are still its own.
        unsafe { libc::kill(-self.0.id().cast_signed(), libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

#[test]
fn the_supervisor_gives_up_after_five_starts_however_early_they_fail() {
    let dir = scratch_dir("launchd-starts");
    installed(&dir);
    ended(&dir);
    let run = || launchd(&dir).args(["service", "run", "--no-such-option"]).output().unwrap();
    for start in 1..=5 {
        let out = run();
        // A failure, which launchd starts again.
        assert_eq!(out.status.code(), Some(1), "start {start}: {}", stderr(&out));
        let record = std::fs::read_to_string(state_file(&dir, "service-stopped")).unwrap();
        assert!(record.starts_with("failed\n"), "start {start}: {record}");
        assert!(record.contains("--no-such-option"), "{record}");
    }
    let out = run();
    // Given up: 0, so launchd doesn't start it again.
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("taskman attach starts it again"), "{}", stderr(&out));
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(3));
    let said = stdout(&out);
    assert!(said.starts_with("stopped: it was started 5 times in 10 minutes"), "{said}");
}

#[test]
fn going_through_the_login_shell_counts_a_start_once() {
    let dir = scratch_dir("launchd-login-shell");
    installed(&dir);
    ended(&dir);
    // As the agent runs it: through the login shell, which runs it again, counted.
    let run = || {
        let args = ["service", "run", "--login-shell", "/bin/sh", "--no-such-option"];
        launchd(&dir).args(args).output().unwrap()
    };
    for start in 1..=5 {
        let out = run();
        assert_eq!(out.status.code(), Some(1), "start {start}: {}", stderr(&out));
        // The second run, through the shell, read the option.
        assert!(stderr(&out).contains("--no-such-option"), "{}", stderr(&out));
        let starts = std::fs::read_to_string(state_file(&dir, "service-starts")).unwrap();
        assert_eq!(starts.lines().count(), start, "{starts}");
    }
    let out = run();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stderr(&out).contains("started 5 times in 10 minutes"), "{}", stderr(&out));
}
