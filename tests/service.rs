//! `taskman service install`, `uninstall` and `status` against stubs of systemctl and loginctl
//! that keep a fake user manager's state in files, so no test reaches the machine's own systemd.
//! Install writes the unit into the user manager's folder, reloads, enables and starts it, and
//! turns lingering on, noting in the unit that it did, which a reinstall keeps and uninstall
//! reads to turn it off again; status says what systemd says, and never "quit" when systemd
//! doesn't answer. Neither touches a unit taskman didn't write. The supervisor the unit runs
//! (`taskman service run`) is run on a real tmux, on a socket folder of the test's own and with no
//! user bus to reach: a stop has taskman save and quit, and only the user's quit ends it cleanly
//! (a crash, a signal from elsewhere, the server gone or a failed start are failures, which
//! systemd restarts), while another taskman on the state ends it with the status that isn't.
#![cfg(target_os = "linux")]

mod common;

use common::{Tui, scratch_dir, script, taskman};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A fake user manager in `dir/sd`: its unit folder is `dir/home/.config/systemd/user`, and its
/// state is files there: `active` and `linger`; `unreachable`, `refuse-linger` and `start-fails`
/// to fail; `unclear-linger` for a loginctl whose answer isn't yes or no; `masked`, and `etc` for a
/// taskman.service in /etc. Its tmux has the service's session once it starts (`session`), or
/// after the number of looks in `session-after`, and says it's the version in `tmux-version`.
/// Each start is a run of its own (`run`), and the unit is enabled but for what `enabled` says.
/// `stops-attached` is how many attaches a stop ends, each recorded as the supervisor does, under
/// the run it ended, or as `record` says (empty for no record); `start-stopped` has the next start
/// stopped so before its session comes. Every call goes to `dir/calls`, a line each.
fn fake_systemd(dir: &Path) -> PathBuf {
    let sd = dir.join("sd");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&sd).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let units = dir.join("home/.config/systemd/user");
    let unit = units.join("taskman.service");
    let calls = dir.join("calls");
    let state = dir.join("state/taskman");
    let serving = common::fake_service_taskman(&dir.join("sd"), &state);
    let (sd, unit, calls, units) = (sd.display(), unit.display(), calls.display(), units.display());
    let state = state.display();
    script(
        &bin,
        "systemctl",
        &format!(
            r#"#!/bin/sh
echo "systemctl $*" >> '{calls}'
{serving}
if [ -e '{sd}/unreachable' ]; then
  echo "Failed to connect to bus: No medium found" >&2; exit 1
fi
case "$*" in
  "--user show -P UnitPath")
    echo "{units}.control /run/user/1000/systemd/user.control {units} /etc/systemd/user" ;;
  "--user show -P SystemState") cat '{sd}/manager' 2>/dev/null || echo running ;;
  "--user show taskman.service -p "*)
    if [ -e '{sd}/masked' ]; then
      printf 'LoadState=masked\nActiveState=inactive\nResult=success\n'
      echo "FragmentPath=/etc/systemd/user/taskman.service"
    elif [ -e '{unit}' ]; then
      printf 'LoadState=loaded\nActiveState=%s\nSubState=%s\nResult=%s\nNRestarts=%s\n' \
        "$(cat '{sd}/active' 2>/dev/null || echo inactive)" \
        "$(cat '{sd}/sub' 2>/dev/null || echo x)" \
        "$(cat '{sd}/result' 2>/dev/null || echo success)" \
        "$(cat '{sd}/restarts' 2>/dev/null || echo 0)"
      printf 'StartLimitBurst=5\nStartLimitIntervalUSec=10min\n'
      echo "InvocationID=$(cat '{sd}/run' 2>/dev/null)"
      echo "UnitFileState=$(cat '{sd}/enabled' 2>/dev/null || echo enabled)"
      echo "FragmentPath={unit}"
      # What the next look sees: the service ending, say.
      if [ -e '{sd}/active-next' ]; then mv '{sd}/active-next' '{sd}/active'; fi
    elif [ -e '{sd}/moved' ]; then
      # Loaded from where the manager's config folder was when it was installed.
      printf 'LoadState=loaded\nActiveState=inactive\nResult=success\n'
      echo "FragmentPath=$(cat '{sd}/moved')"
    elif [ -e '{sd}/etc' ]; then
      printf 'LoadState=loaded\nActiveState=active\nResult=success\n'
      echo "FragmentPath=/etc/systemd/user/taskman.service"
    else
      printf 'LoadState=not-found\nActiveState=inactive\nResult=success\nFragmentPath=\n'
    fi ;;
  "--user start taskman.service")
    if [ -e '{sd}/start-fails' ]; then
      echo "Job for taskman.service failed." >&2; exit 1
    fi
    if [ -e '{sd}/start-refused' ]; then cat '{sd}/start-refused' >&2; exit 1; fi
    echo "x$(cat '{sd}/run' 2>/dev/null)" > '{sd}/run'
    if [ -e '{sd}/start-stopped' ]; then
      rm '{sd}/start-stopped'
      mkdir -p '{state}'; cp '{sd}/run' '{state}/service-stopped-run'
      echo inactive > '{sd}/active'; exit 0
    fi
    if [ -e '{sd}/start-stops' ]; then echo inactive > '{sd}/active'; exit 0; fi
    # Still starting at the next look, as after a crash, with RestartSec to wait out.
    if [ -e '{sd}/start-activating' ]; then
      echo activating > '{sd}/active'; echo active > '{sd}/active-next'; exit 0
    fi
    echo active > '{sd}/active'
    serve
    [ -e '{sd}/session-after' ] || touch '{sd}/session' ;;
  "--user disable --now taskman.service")
    if [ -e '{sd}/stop-fails' ]; then
      echo "Job for taskman.service failed." >&2; exit 1
    fi
    echo inactive > '{sd}/active'; rm -f '{sd}/session'; unserve
    # The service's taskman quits: here, the process holding the state folder's lock.
    if [ -e '{sd}/stop-kills' ]; then
      kill "$(cat '{state}/lock')"
      until flock -n -s '{state}/lock' true; do sleep 0.05; done
    fi ;;
esac
"#
        ),
    );
    script(
        &bin,
        "loginctl",
        &format!(
            r#"#!/bin/sh
echo "loginctl $*" >> '{calls}'
case "$1" in
  show-user)
    if [ -e '{sd}/unclear-linger' ]; then echo maybe; exit 0; fi
    cat '{sd}/linger' 2>/dev/null || echo no ;;
  enable-linger)
    if [ -e '{sd}/refuse-linger' ]; then
      echo "Could not enable linger: Access denied" >&2; exit 1
    fi
    echo yes > '{sd}/linger'
    if [ -e '{sd}/lock-units' ]; then chmod a-w '{units}'; fi ;;
  disable-linger) echo no > '{sd}/linger' ;;
esac
"#
        ),
    );
    // tmux for `taskman attach`: the service's session is there once the fake systemd starts it,
    // and attaching only says so.
    script(
        &bin,
        "tmux",
        &format!(
            r#"#!/bin/sh
[ "$*" = -V ] && {{ cat '{sd}/tmux-version' 2>/dev/null || echo 'tmux 3.4'; exit 0; }}
echo "tmux $*" >> '{calls}'
{serving}
case "$*" in
  "-S "*" has-session -t taskman")
    if [ -e '{sd}/session-after' ]; then
      left=$(($(cat '{sd}/session-after') - 1))
      echo $left > '{sd}/session-after'
      [ $left -le 0 ] && touch '{sd}/session'
    fi
    [ -e '{sd}/session' ] ;;
  "-N -S "*" attach-session -t taskman")
    # The service is stopped as this attaches: tmux says so as it does for `attach-ends`, or on
    # its error output (`stops-saying`), when the server ended just before it connected.
    left=$(cat '{sd}/stops-attached' 2>/dev/null || echo 0)
    if [ "$left" -gt 0 ]; then
      echo $((left - 1)) > '{sd}/stops-attached'
      rm -f '{sd}/session'
      if [ -e '{sd}/record' ]; then cat '{sd}/record'; else cat '{sd}/run'; fi \
        > '{state}/service-stopped-run'
      echo deactivating > '{sd}/active'; echo inactive > '{sd}/active-next'
      if [ -e '{sd}/stops-saying' ]; then cat '{sd}/stops-saying' >&2; exit 1; fi
      echo "[server exited]"; exit 1
    fi
    # The server ends while attached: a quit, say. tmux says so on its output.
    # The unit is as `attach-active` says then, and as `attach-active-next` says at the next
    # look; inactive, as after a quit, without them.
    if [ -e '{sd}/attach-ends' ]; then
      rm -f '{sd}/session'
      cat '{sd}/attach-active' 2>/dev/null > '{sd}/active' || echo inactive > '{sd}/active'
      if [ -e '{sd}/attach-active-next' ]; then mv '{sd}/attach-active-next' '{sd}/active-next'; fi
      echo "[server exited]"; exit 1
    fi
    # Attached until a signal, which tmux takes as a detach.
    if [ -e '{sd}/attach-waits' ]; then
      trap 'echo TERM > "{sd}/attach-signal"; kill $!; exit 0' TERM
      trap 'echo HUP > "{sd}/attach-signal"; kill $!; exit 0' HUP
      echo $$ > '{sd}/attach-pid'
      # Its output elsewhere: should it outlive the trap's kill, it holds no pipe of attach's.
      sleep 30 >/dev/null 2>&1 & wait $!
      exit 0
    fi
    # The server ended just before this connected.
    if [ -e '{sd}/attach-gone' ]; then
      rm -f '{sd}/session'
      echo "error connecting to /tmp/tmux-1000/taskman (No such file or directory)" >&2; exit 1
    fi
    echo "attached; TMUX=${{TMUX-unset}}" ;;
  *) exit 1 ;;
esac
"#
        ),
    );
    dir.join("home/.config/systemd/user/taskman.service")
}

fn service(dir: &Path, args: &[&str]) -> Output {
    let mut cmd = taskman(dir);
    cmd.env("TASKMAN_TEST_SYSTEMD", "yes").env("XDG_RUNTIME_DIR", dir.join("run"));
    cmd.arg("service").args(args).output().unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn calls(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("calls")).unwrap_or_default();
    text.lines().map(String::from).collect()
}

fn linger(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("sd/linger")).unwrap_or_default().trim().to_string()
}

#[test]
fn install_writes_the_unit_starts_it_and_lingers() {
    let dir = scratch_dir("service-install");
    let unit = fake_systemd(&dir);
    let out = service(&dir, &["install"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let said = stdout(&out);
    assert!(said.contains("Installed: taskman runs in the background, in tmux."), "{said}");
    assert!(said.contains("Attach with: taskman attach"), "{said}");
    assert!(said.contains("It starts when this machine boots"), "{said}");

    let text = std::fs::read_to_string(&unit).unwrap();
    let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_taskman")).unwrap();
    let exec = text.lines().find(|l| l.starts_with("ExecStart=")).unwrap();
    assert!(exec.contains(&format!("exec {} service run --path ", exe.display())), "{exec}");
    assert!(text.contains("# taskman-enabled-linger: yes\n"), "{text}");
    assert!(text.contains("# PATH recorded at install: 20"), "{text}");
    assert_eq!(linger(&dir), "yes");

    let calls = calls(&dir);
    let order: Vec<&str> =
        calls.iter().map(String::as_str).filter(|c| !c.contains(" show")).collect();
    let name =
        order.iter().find_map(|c| c.strip_prefix("loginctl enable-linger --no-ask-password "));
    assert!(name.is_some_and(|n| !n.is_empty()), "{calls:?}");
    // Lingering last, once nothing else can fail, then the note that install turned it on.
    assert_eq!(
        order[..4],
        [
            "systemctl --user daemon-reload",
            "systemctl --user enable taskman.service",
            "systemctl --user reset-failed taskman.service",
            "systemctl --user start taskman.service",
        ],
        "{calls:?}"
    );
    assert!(order[4].starts_with("loginctl enable-linger"), "{calls:?}");
    assert_eq!(order[5..], ["systemctl --user daemon-reload"], "{calls:?}");
}

#[test]
fn a_reinstall_keeps_the_linger_note_for_uninstall() {
    let dir = scratch_dir("service-reinstall");
    let unit = fake_systemd(&dir);
    assert!(service(&dir, &["install"]).status.success());
    // Lingering is on by now, so this install doesn't turn it on: it keeps the first one's note.
    let again = service(&dir, &["install"]);
    assert!(again.status.success(), "{}", stderr(&again));
    assert!(stdout(&again).contains("Installed again. taskman runs in the service already"));
    assert!(std::fs::read_to_string(&unit).unwrap().contains("# taskman-enabled-linger: yes\n"));
    let enables = calls(&dir).iter().filter(|c| c.contains("enable-linger")).count();
    assert_eq!(enables, 1, "{:?}", calls(&dir));

    let out = service(&dir, &["uninstall"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let said = stdout(&out);
    assert!(said.contains("Stopping taskman: it saves and quits as on ctrl+a q."), "{said}");
    assert!(said.contains("Removed the taskman service."), "{said}");
    assert!(!unit.exists());
    assert_eq!(linger(&dir), "no");
    let calls = calls(&dir);
    assert!(calls.contains(&"systemctl --user disable --now taskman.service".to_string()));
    let tail: Vec<&str> = calls[calls.len() - 3..].iter().map(String::as_str).collect();
    assert_eq!(
        tail[..2],
        ["systemctl --user daemon-reload", "systemctl --user reset-failed taskman.service"]
    );
    assert!(tail[2].starts_with("loginctl disable-linger --no-ask-password "), "{calls:?}");
}

#[test]
fn lingering_that_was_on_stays_on() {
    let dir = scratch_dir("service-lingering");
    let unit = fake_systemd(&dir);
    std::fs::write(dir.join("sd/linger"), "yes\n").unwrap();
    assert!(service(&dir, &["install"]).status.success());
    assert!(!std::fs::read_to_string(&unit).unwrap().contains("taskman-enabled-linger"));
    assert!(service(&dir, &["uninstall"]).status.success());
    assert_eq!(linger(&dir), "yes");
    assert!(!calls(&dir).iter().any(|c| c.contains("enable-linger")), "{:?}", calls(&dir));
}

#[test]
fn refused_lingering_finishes_and_says_what_to_run() {
    let dir = scratch_dir("service-refused");
    let unit = fake_systemd(&dir);
    std::fs::write(dir.join("sd/refuse-linger"), "").unwrap();
    let out = service(&dir, &["install"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let said = stdout(&out);
    assert!(
        said.contains(
            "Lingering is off (Could not enable linger: Access denied), so the service stops \
             when you log out and doesn't\nstart when this machine boots: it runs only while \
             you're logged in."
        ),
        "{said}"
    );
    assert!(said.contains("\n  sudo loginctl enable-linger "), "{said}");
    assert!(!std::fs::read_to_string(&unit).unwrap().contains("taskman-enabled-linger"));
    let status = service(&dir, &["status"]);
    assert!(
        stdout(&status).contains(
            "Starts at boot: no, and it stops when you log out, until you run: sudo loginctl \
             enable-linger "
        ),
        "{}",
        stdout(&status)
    );
}

#[test]
fn status_says_what_systemd_says() {
    let dir = scratch_dir("service-status");
    fake_systemd(&dir);
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(stdout(&out), "not installed: taskman service install sets it up\n");

    assert!(service(&dir, &["install"]).status.success());
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let said = stdout(&out);
    assert!(said.starts_with("running\n"), "{said}");
    assert!(said.contains("Starts at boot: yes\n"), "{said}");
    assert!(
        said.contains("PATH: recorded when you installed, just now; run install again"),
        "{said}"
    );

    std::fs::write(dir.join("sd/active"), "inactive\n").unwrap();
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(3));
    assert!(stdout(&out).starts_with("stopped: taskman was quit; taskman attach starts it again"));
}

#[test]
fn an_unreachable_systemd_is_an_error_not_a_quit() {
    let dir = scratch_dir("service-unreachable");
    fake_systemd(&dir);
    std::fs::write(dir.join("sd/unreachable"), "").unwrap();
    let out = service(&dir, &["status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).is_empty());
    let err = stderr(&out);
    assert!(err.contains("couldn't reach your user's systemd: Failed to connect to bus"), "{err}");
    assert!(!err.contains("XDG_RUNTIME_DIR"), "{err}");

    // As under su or sudo: no user session to find the manager with.
    let mut cmd = taskman(&dir);
    cmd.env("TASKMAN_TEST_SYSTEMD", "yes").env_remove("XDG_RUNTIME_DIR");
    let out = cmd.args(["service", "install"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(err.contains("This shell has no user session (no XDG_RUNTIME_DIR), as under su"));
    assert!(!dir.join("home/.config/systemd/user/taskman.service").exists());
}

#[test]
fn needs_systemd() {
    let dir = scratch_dir("service-nosystemd");
    fake_systemd(&dir);
    for command in ["install", "uninstall", "status"] {
        let mut cmd = taskman(&dir);
        cmd.env("TASKMAN_TEST_SYSTEMD", "no");
        let out = cmd.args(["service", command]).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            stderr(&out),
            "taskman service: taskman service needs systemd, and this machine doesn't run it\n"
        );
    }
    assert!(calls(&dir).is_empty(), "{:?}", calls(&dir));
}

#[test]
fn uninstall_without_a_unit() {
    let dir = scratch_dir("service-none");
    fake_systemd(&dir);
    let out = service(&dir, &["uninstall"]);
    assert!(out.status.success());
    assert_eq!(stdout(&out), "The taskman service isn't installed.\n");
    assert!(!calls(&dir).iter().any(|c| c.contains("disable")));
}

#[test]
fn asks_for_a_command() {
    let dir = scratch_dir("service-usage");
    fake_systemd(&dir);
    for args in [&[][..], &["restart"], &["status", "now"], &["--now"]] {
        let out = service(&dir, args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(stderr(&out).contains("Usage: taskman service install|uninstall|status"));
    }
    let help = service(&dir, &["--help"]);
    assert!(help.status.success());
    assert!(stdout(&help).starts_with("Usage: taskman service"));
}

// ---- the supervisor, on a real tmux ---------------------------------------------------------

/// Whether tmux is here to test the supervisor on. CI installs it, so there a missing tmux fails
/// the test rather than skip it unseen.
fn tmux_here() -> bool {
    let here = Command::new("tmux").arg("-V").output().is_ok_and(|o| o.status.success());
    assert!(
        here || std::env::var_os("CI").is_none(),
        "tmux isn't installed, and CI should have it"
    );
    if !here {
        eprintln!("tmux isn't installed: skipping the supervisor's test");
    }
    here
}

/// Where the supervisor's server in `dir` has its socket: named as a development build names it
/// (`taskman-dev`), in the test's own socket folder (`TMUX_TMPDIR`).
fn socket(dir: &Path) -> PathBuf {
    // SAFETY: getuid reads no memory and can't fail.
    dir.join(format!("tmux/tmux-{}/taskman-dev", unsafe { libc::getuid() }))
}

/// tmux on the supervisor's server in `dir` (`tmux_at`).
fn tmux(dir: &Path) -> Command {
    tmux_at(&socket(dir))
}

/// tmux on the server on `sock`, by its path (`-S`), with neither `TMUX` nor `TMUX_TMPDIR` to lead
/// it elsewhere: tmux takes a `TMUX_TMPDIR` that isn't there for /tmp, without a word, whereas a
/// missing socket is only "no server". Every tmux call of the tests goes through here.
fn tmux_at(sock: &Path) -> Command {
    let mut cmd = Command::new("tmux");
    cmd.env_remove("TMUX").env_remove("TMUX_TMPDIR").arg("-S").arg(sock);
    cmd
}

/// Runs `cmd` for its output, killing it if it takes longer than `limit`: a server that's stuck
/// mustn't hold up the test's end.
fn output_for(cmd: &mut Command, limit: Duration) -> Option<Output> {
    let child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let child = child.ok()?;
    let pid = child.id().cast_signed();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(child.wait_with_output()));
    match rx.recv_timeout(limit) {
        Ok(out) => out.ok(),
        Err(_) => {
            // SAFETY: kill sends a signal and touches no memory; the child isn't reaped until the
            // thread's wait returns, so the pid is still its.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            let _ = rx.recv();
            None
        }
    }
}

/// The pid of the tmux server in `dir`, if one answers.
fn server_pid_now(dir: &Path) -> Option<i32> {
    let out = output_for(tmux(dir).args(["display-message", "-p", "#{pid}"]), LIMIT / 6)?;
    stdout(&out).trim().parse().ok()
}

/// Waits up to `limit` for `pid` to end; whether it has.
fn ends_within(pid: i32, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    while !ended_process(pid) {
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// The supervisor in a scratch folder and its server, ended however the test ends, in the order
/// tmux's own tests end theirs: the server stopped (`kill-server`), then a wait for it and the
/// supervisor to end, then the folder removed by the test's `Scratch`; kept, with what it holds,
/// when either runs on (`common::keep`), and when the test failed off CI. The supervisor is asked
/// to stop too, as systemd would, which stops it at any stage, a start included. Two supervisors in
/// one folder each have a guard: every test that has two waits for the first to end before it
/// starts the second.
struct Server {
    dir: PathBuf,
    /// The supervisor, as a pidfd taken as it was started: that process however its pid is reaped
    /// and used again.
    supervisor: OwnedFd,
}

impl Drop for Server {
    fn drop(&mut self) {
        let first = server_pid_now(&self.dir);
        pidfd_signal(&self.supervisor, libc::SIGTERM);
        let _ = output_for(tmux(&self.dir).arg("kill-server"), LIMIT / 6);
        let supervisor_ended = pidfd_ended(&self.supervisor, LIMIT / 3)
            || pidfd_signal(&self.supervisor, libc::SIGKILL)
                && pidfd_ended(&self.supervisor, LIMIT / 3);
        // One the supervisor started as it was asked to stop.
        let then = server_pid_now(&self.dir);
        if then.is_some() {
            let _ = output_for(tmux(&self.dir).arg("kill-server"), LIMIT / 6);
        }
        let servers_ended = [first, then].into_iter().flatten().all(|p| ends_within(p, LIMIT / 3));
        // The folder is the test's `Scratch`, which removes it once the test ends.
        if !(supervisor_ended && servers_ended) {
            common::keep(&self.dir, "its supervisor or tmux server still runs");
        }
    }
}

/// A pidfd for `pid`.
fn pidfd(pid: u32) -> Option<OwnedFd> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: pidfd_open takes a pid and flags, reads no memory, and returns a new descriptor or
    // -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    // SAFETY: a descriptor pidfd_open just made, owned by nothing else.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(i32::try_from(fd).unwrap()) })
}

/// Sends `signal` to the process behind the pidfd `fd`; whether it was sent.
fn pidfd_signal(fd: &OwnedFd, signal: libc::c_int) -> bool {
    let info = std::ptr::null::<libc::siginfo_t>();
    // SAFETY: pidfd_send_signal reads the descriptor; `info` is null, so it reads no memory.
    unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, info, 0u32) == 0 }
}

/// Whether the process behind the pidfd `fd` has ended, or ends within `limit`: the pidfd is
/// readable once it has, reaped or not.
fn pidfd_ended(fd: &OwnedFd, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    loop {
        let mut fds = [libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        let left = until.saturating_duration_since(Instant::now());
        let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: poll reads and writes the one pollfd in `fds`, which outlives the call.
        match unsafe { libc::poll(fds.as_mut_ptr(), 1, ms) } {
            n if n > 0 => return true,
            0 => return false,
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return false,
        }
    }
}

/// The environment `taskman(dir)` gives, on `cmd`.
fn test_env(cmd: &mut Command, dir: &Path) {
    for (k, v) in taskman(dir).get_envs() {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
}

/// A copy of the taskman under test in the test's folder `dir`, which goes with it, checked to name
/// its tmux server `taskman-dev` before a supervisor runs it. The supervisor tests run the copy, so
/// what was checked is what runs: another worktree building into a shared target folder can put an
/// older binary in its place meanwhile, whose supervisor names the release's server (`-L taskman`),
/// which a test with no socket folder (`TMUX_TMPDIR` missing) would send to /tmp's, a real
/// service's. Any build that names `taskman-dev` also has the tests' stand-in for /tmp
/// (`TASKMAN_TEST_TMUX_TMP`), in a debug build only.
fn checked_taskman(dir: &Path) -> PathBuf {
    if !cfg!(debug_assertions) {
        panic!("the supervisor tests need a debug build");
    }
    let program = dir.join("taskman");
    // cp, not std::fs::copy: see tests/uninstall.rs's copy_to.
    let copied = Command::new("sh")
        .args(["-c", r#"cp "$1" "$2.tmp" && mv "$2.tmp" "$2""#, "sh"])
        .arg(env!("CARGO_BIN_EXE_taskman"))
        .arg(&program)
        .status()
        .unwrap();
    assert!(copied.success());
    let mut usage = Command::new(&program);
    test_env(&mut usage, dir);
    let usage = usage.args(["attach", "--help"]).output().unwrap();
    assert!(
        stdout(&usage).contains("tmux -N -L taskman-dev attach"),
        "{} doesn't name its tmux taskman-dev: rebuild it",
        env!("CARGO_BIN_EXE_taskman")
    );
    program
}

/// The supervisor's record of a stop, which names the start it ended (`supervisor`'s
/// INVOCATION_ID).
fn stop_record(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join("state/taskman/service-stopped-run")).ok()
}

/// The user bus the tests give the supervisor: one that isn't there, so tmux's systemd support
/// never reaches the developer's own user manager, whatever the test does.
const BUS: &str = "unix:path=/nonexistent/taskman-test-bus";

/// `taskman service run` in `dir` with `args`, as the unit runs it but with systemd's variables
/// made up, so the test sees them kept from taskman.
fn supervisor(dir: &Path, args: &[&str]) -> (Child, Server) {
    supervisor_with(dir, args, &[])
}

/// `supervisor`, with `env` set too.
fn supervisor_with(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (Child, Server) {
    let env: Vec<_> = env.iter().map(|(k, v)| (*k, std::ffi::OsStr::new(v))).collect();
    supervisor_with_os(dir, args, &env)
}

/// `supervisor_with`, with values that needn't be text.
fn supervisor_with_os(
    dir: &Path,
    args: &[&str],
    env: &[(&str, &std::ffi::OsStr)],
) -> (Child, Server) {
    std::fs::create_dir_all(dir.join("tmux")).unwrap();
    std::fs::create_dir_all(dir.join("run")).unwrap();
    let mut cmd = Command::new(checked_taskman(dir));
    test_env(&mut cmd, dir);
    cmd.env("TMUX_TMPDIR", dir.join("tmux"))
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("DBUS_SESSION_BUS_ADDRESS", BUS)
        .env("INVOCATION_ID", "0123456789abcdef")
        .env("JOURNAL_STREAM", "8:12345")
        .env("MEMORY_PRESSURE_WATCH", "/sys/fs/cgroup/taskman.service/memory.pressure")
        .args(["service", "run"])
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let Some(supervisor) = pidfd(child.id()) else {
        let why = std::io::Error::last_os_error();
        // Before anything waits for it, so the pid is still the child's.
        let _ = child.kill();
        let _ = child.wait();
        panic!("pidfd_open failed ({why}): these tests need Linux 5.3 or newer");
    };
    (child, Server { dir: dir.to_path_buf(), supervisor })
}

/// Waits up to `LIMIT` for `cond`, failing with `what` and the pane's screen.
fn wait_for(dir: &Path, what: &str, mut cond: impl FnMut() -> bool) {
    let until = Instant::now() + LIMIT;
    while !cond() {
        if Instant::now() > until {
            let screen = tmux(dir).args(["capture-pane", "-p", "-t", "taskman"]).output();
            let screen = screen.map(|o| stdout(&o)).unwrap_or_default();
            panic!("timed out waiting for {what}; the pane shows:\n{screen}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

const LIMIT: Duration = Duration::from_secs(30);

/// The TUI's heartbeat, there while it runs and removed as it quits.
fn alive(dir: &Path) -> PathBuf {
    dir.join("state/taskman/inbox/alive")
}

/// The pane's process, taskman, once it runs.
fn pane_pid(dir: &Path) -> i32 {
    wait_for(dir, "taskman to start", || alive(dir).exists());
    let out = tmux(dir).args(["display-message", "-p", "-t", "taskman", "#{pane_pid}"]).output();
    stdout(&out.unwrap()).trim().parse().unwrap()
}

/// Whether `pid` has ended: gone, or a zombie not yet reaped.
fn ended_process(pid: i32) -> bool {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    stat.rsplit_once(") ").is_none_or(|(_, rest)| rest.starts_with(['Z', 'X']))
}

fn running(pid: i32) -> bool {
    // SAFETY: signal 0 checks the process exists, sending nothing.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A process's environment, a variable a line.
fn environment(pid: i32) -> Vec<String> {
    let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap();
    env.split(|&b| b == 0).map(|v| String::from_utf8_lossy(v).into_owned()).collect()
}

/// Waits for taskman to have drawn its screen, so it has its terminal, and for the supervisor's
/// tmux client, which started it, to have ended: its one child left is its tmux server.
fn drawn(dir: &Path, supervisor: &Child) {
    pane_pid(dir);
    wait_for(dir, "taskman to draw", || {
        let screen = tmux(dir).args(["capture-pane", "-p", "-t", "taskman"]).output();
        screen.is_ok_and(|o| !stdout(&o).trim().is_empty())
    });
    let server = server_pid(dir).to_string();
    wait_for(dir, "the supervisor's tmux client to end", || {
        children(supervisor.id()) == [server.as_str()]
    });
}

/// The pids of `pid`'s children.
fn children(pid: u32) -> Vec<String> {
    let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"));
    children.unwrap_or_default().split_whitespace().map(str::to_string).collect()
}

/// `pid`'s process group.
fn group(pid: u32) -> u32 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let (_, rest) = stat.rsplit_once(") ").unwrap();
    // After the name: state, ppid, pgrp.
    rest.split(' ').nth(2).unwrap().parse().unwrap()
}

/// The supervisor's tmux server's pid.
fn server_pid(dir: &Path) -> i32 {
    let out = tmux(dir).args(["display-message", "-p", "#{pid}"]).output().unwrap();
    stdout(&out).trim().parse().unwrap()
}

/// Whether `pid` catches SIGTERM, which the supervisor does from the start.
fn catches_sigterm(pid: u32) -> bool {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let caught = status.lines().find_map(|l| l.strip_prefix("SigCgt:")).unwrap_or("0");
    u64::from_str_radix(caught.trim(), 16).is_ok_and(|bits| bits & (1 << (libc::SIGTERM - 1)) != 0)
}

/// Whether `pid` ignores SIGTERM.
fn ignores_sigterm(pid: i32) -> bool {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let ignored = status.lines().find_map(|l| l.strip_prefix("SigIgn:")).unwrap_or("0");
    u64::from_str_radix(ignored.trim(), 16).is_ok_and(|bits| bits & (1 << (libc::SIGTERM - 1)) != 0)
}

/// Waits for the supervisor to end, returning its exit status and what it said.
fn ended(dir: &Path, mut child: Child) -> (Option<i32>, String) {
    let until = Instant::now() + LIMIT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut err = String::new();
            std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
            return (status.code(), err);
        }
        if Instant::now() > until {
            let screen = tmux(dir).args(["capture-pane", "-p", "-t", "taskman"]).output();
            panic!("the supervisor didn't end; the pane shows:\n{}", stdout(&screen.unwrap()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_stop_has_taskman_save_and_quit() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-stop");
    let (child, _server) = supervisor(&dir, &["--path", "/installed/bin:/usr/bin"]);
    let pid = pane_pid(&dir);
    // The pane's environment: install's PATH first, the user bus, and nothing systemd told the
    // supervisor about the service.
    let env = environment(pid);
    let path = env.iter().find_map(|v| v.strip_prefix("PATH=")).unwrap();
    assert!(path.starts_with("/installed/bin:/usr/bin:"), "{path}");
    assert!(path.split(':').filter(|d| *d == "/usr/bin").count() == 1, "{path}");
    for var in ["INVOCATION_ID=", "JOURNAL_STREAM=", "MEMORY_PRESSURE_WATCH="] {
        assert!(!env.iter().any(|v| v.starts_with(var)), "{var} reached taskman");
    }
    assert!(env.contains(&format!("DBUS_SESSION_BUS_ADDRESS={BUS}")), "{env:?}");
    // The server, which would move the pane out of the service, has no bus to ask.
    let server = environment(server_pid(&dir));
    assert!(server.contains(&"DBUS_SESSION_BUS_ADDRESS=unix:path=/dev/null".into()), "{server:?}");

    // A stop before taskman catches signals would kill it.
    wait_for(&dir, "taskman to catch signals", || catches_sigterm(pid.cast_unsigned()));
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    // It quit as on ctrl+a q, which removes the heartbeat; a kill leaves it.
    assert!(!alive(&dir).exists());
    // But not by it, so attach may start it again.
    assert_eq!(stop_record(&dir).as_deref(), Some("0123456789abcdef\n"));
    // Ended: a zombie until the server's end hands it to init to reap.
    wait_for(&dir, "taskman's process to end", || ended_process(pid));
    assert!(!tmux(&dir).args(["has-session"]).output().unwrap().status.success());
}

#[test]
fn a_tmux_conf_ending_detached_sessions_doesnt_end_the_service() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-tmux-conf");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let conf = "set -g destroy-unattached on\nset -g exit-unattached on\n";
    std::fs::write(dir.join("home/.tmux.conf"), conf).unwrap();
    let (child, _server) = supervisor(&dir, &[]);
    drawn(&dir, &child);
    let pid = pane_pid(&dir);
    wait_for(&dir, "taskman to catch signals", || catches_sigterm(pid.cast_unsigned()));
    assert!(tmux(&dir).args(["has-session", "-t", "taskman"]).status().unwrap().success());
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
}

#[test]
fn attach_leaves_the_tmux_conf_to_the_supervisors_start() {
    if !tmux_here() {
        return;
    }
    // A tmux.conf with a command tmux waits for, as plugin managers have: what comes after it
    // applies after the supervisor's start only if that start isn't the server's first client.
    // attach polling for the session as the service starts comes first only by chance;
    // `attach_asks_tmux_nothing_until_the_services_taskman_holds_the_state` is the sure check.
    let dir = scratch_dir("service-conf-wait");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "failed").unwrap();
    // The real supervisor's taskman, not the fake's; the real tmux, for attach as for it.
    std::fs::write(dir.join("sd/no-serve"), "").unwrap();
    common::unserve(&dir.join("sd"));
    std::fs::remove_file(dir.join("bin/tmux")).unwrap();
    let conf = "run-shell 'sleep 1'\nset -g history-limit 12345\nset -g destroy-unattached on\n";
    std::fs::write(dir.join("home/.tmux.conf"), conf).unwrap();
    let (done, attached) = std::sync::mpsc::channel();
    let attaching = dir.clone();
    std::thread::spawn(move || {
        let tmpdir = attaching.join("tmux").display().to_string();
        let _ = done.send(attach(&attaching, &[("TMUX_TMPDIR", &tmpdir)]));
    });
    wait_for(&dir, "attach to start the service", || {
        calls(&dir).iter().any(|c| c == "systemctl --user start taskman.service")
    });
    let (child, _server) = supervisor(&dir, &[]);
    drawn(&dir, &child);
    // Done once the session was there: it has no terminal to attach with.
    attached.recv_timeout(LIMIT).expect("attach to end");
    let pane = tmux(&dir).args(["display", "-p", "-t", "taskman", "#{history_limit}"]).output();
    assert_eq!(stdout(&pane.unwrap()).trim(), "12345");
    assert!(tmux(&dir).args(["has-session", "-t", "taskman"]).status().unwrap().success());
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
}

/// Every SGR in `raw` (`\e[…m`), once each, in the order first sent: for a failure to show.
fn sgrs(raw: &[u8]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for (i, w) in raw.windows(2).enumerate() {
        if w != b"\x1b[" {
            continue;
        }
        let params: Vec<u8> = raw[i + 2..]
            .iter()
            .copied()
            .take_while(|b| b.is_ascii_digit() || b";:".contains(b))
            .collect();
        if raw.get(i + 2 + params.len()) == Some(&b'm') {
            let sgr = String::from_utf8_lossy(&params).into_owned();
            if !seen.contains(&sgr) {
                seen.push(sgr);
            }
        }
    }
    seen
}

/// Every SGR in `raw` that sets one of the first 16 colours in the short form (`30`-`37`,
/// `40`-`47`, `90`-`97`, `100`-`107`), which a terminal showing bold in bright colours brightens.
fn short_colours(raw: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    for (i, w) in raw.windows(2).enumerate() {
        if w != b"\x1b[" {
            continue;
        }
        let params: Vec<u8> = raw[i + 2..]
            .iter()
            .copied()
            .take_while(|b| b.is_ascii_digit() || b";:".contains(b))
            .collect();
        if raw.get(i + 2 + params.len()) != Some(&b'm') {
            continue;
        }
        let text = String::from_utf8_lossy(&params).into_owned();
        // `:` parts a parameter's own (`4:3`); taken as their own, as `;` parts are.
        let numbers: Vec<u32> = text.split([';', ':']).map(|p| p.parse().unwrap_or(0)).collect();
        let mut at = 0;
        while let Some(&n) = numbers.get(at) {
            at += match (n, numbers.get(at + 1)) {
                // A colour's own numbers, which aren't SGRs of their own: `5;N` and `2;R;G;B`.
                (38 | 48 | 58, Some(5)) => 3,
                (38 | 48 | 58, Some(2)) => 5,
                (30..=37 | 40..=47 | 90..=97 | 100..=107, _) => {
                    found.push(text.clone());
                    1
                }
                _ => 1,
            };
        }
    }
    found
}

#[test]
fn short_colours_are_told_from_the_long_ones() {
    let none = Vec::<String>::new();
    assert_eq!(short_colours(b"\x1b[38;5;6m\x1b[48;5;3m\x1b[1m\x1b[39m\x1b[49m\x1b[m"), none);
    assert_eq!(short_colours(b"\x1b[38;2;31;32;33m\x1b[48;2;40;100;47m"), none, "truecolour");
    assert_eq!(short_colours(b"\x1b[36m"), ["36"]);
    assert_eq!(short_colours(b"x\x1b[1;30;43mx"), ["1;30;43", "1;30;43"]);
    assert_eq!(short_colours(b"\x1b[96m\x1b[104m"), ["96", "104"]);
    assert_eq!(short_colours(b"\x1b[38;5;6;36m"), ["38;5;6;36"]);
    // An underline's colour, and colons.
    assert_eq!(short_colours(b"\x1b[58;5;35m\x1b[58;2;1;31;2m\x1b[4:3m"), none);
    assert_eq!(short_colours(b"\x1b[4:3;36m"), ["4:3;36"]);
}

#[test]
fn the_services_tmux_sends_colours_as_taskman_wrote_them() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-colours");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    // The user's own overrides, one at an index of its own, whose setaf would undo the service's
    // if it came after it.
    let conf = "set -g terminal-overrides ',*:Tc'\n\
                set -g 'terminal-overrides[5]' 'xterm*:setaf=\\E[3%p1%dm:setab=\\E[4%p1%dm'\n";
    std::fs::write(dir.join("home/.tmux.conf"), conf).unwrap();
    // A ticket, whose selected card's name is cyan and bold; its session a stub.
    common::project(&dir, &["ENG-1"]);
    let stub = common::stub_session(&dir);
    let (child, _server) =
        supervisor_with(&dir, &[], &[("TASKMAN_CLAUDE", stub.to_str().unwrap())]);
    drawn(&dir, &child);
    let overrides = tmux(&dir).args(["show-options", "-gv", "terminal-overrides"]).output();
    let overrides = stdout(&overrides.unwrap());
    let last = overrides.lines().last().unwrap_or_default();
    assert_eq!(last, "*:setaf=\\E[38;5;%p1%dm:setab=\\E[48;5;%p1%dm", "{overrides}");

    // A terminal attached to it gets taskman's colours as taskman writes them, `38;5;N`: the
    // selected card's name and the footer's badge in a basic colour, bold, the status line too.
    let mut cmd = tmux(&dir);
    cmd.args(["attach-session", "-t", "taskman"]);
    let raw = {
        // A folder of its own, which it removes as it ends: the server's guard removes the test's.
        let client = dir.join("client");
        std::fs::create_dir_all(&client).unwrap();
        let mut tui = Tui::start("the_services_tmux_sends_colours", &client, cmd, LIMIT);
        tui.wait_text("stub ready for ENG-1");
        // tmux draws the whole screen on attach, the status line last, in as many writes as it
        // takes: the screen can show the stub's line before the card's row has come.
        // Should one never come, the asserts below say what was sent instead.
        let sent = |what: &[u8]| tui.with(|t| common::contains(&t.raw, what));
        let _ = common::wait_until(|| {
            [&b"\x1b[38;5;6m"[..], b"\x1b[38;5;8m", b"\x1b[48;5;2m"].iter().all(|s| sent(s))
        });
        let raw = tui.with(|t| t.raw.clone());
        tui.send(b"\x02d");
        tui.wait_exit();
        raw
    };
    let seen = sgrs(&raw);
    assert!(common::contains(&raw, b"\x1b[38;5;6m"), "no cyan in 38;5;6 form; it sent {seen:?}");
    // The hints' dark grey, the first of the bright 8: `DarkGray` while taskman's question about
    // the terminal's colours goes unanswered, as it does with no client attached as it starts
    // (src/theme.rs). taskman asks again once a client attaches, but tmux has drawn the screen
    // it had by then, and this terminal doesn't answer anyway.
    assert!(
        common::contains(&raw, b"\x1b[38;5;8m"),
        "no dark grey in 38;5;8 form; it sent {seen:?}"
    );
    // tmux's own status line, green (tmux's default status-style): a background.
    assert!(
        common::contains(&raw, b"\x1b[48;5;2m"),
        "no green background in 48;5;2 form; {seen:?}"
    );
    assert_eq!(short_colours(&raw), Vec::<String>::new());
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
}

/// In the service, `ctrl+a q` then `d` detaches only the terminal that pressed it, even when
/// another attached was active since (its mouse moved): that one stays attached, and taskman and
/// its sessions run on. Enter there still quits, saving, and the supervisor ends.
#[test]
fn the_quit_dialogs_d_detaches_only_the_terminal_that_pressed_it() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-detach");
    common::project(&dir, &["ENG-1"]);
    let stub = common::stub_session(&dir);
    // The detach waits for this, so the test can make the other terminal active first.
    let go = dir.join("detach-go");
    let env = [
        ("TASKMAN_CLAUDE", stub.to_str().unwrap()),
        ("TASKMAN_TEST_DETACH_WAITS", go.to_str().unwrap()),
    ];
    let (child, _server) = supervisor_with(&dir, &[], &env);
    drawn(&dir, &child);
    let pane = pane_pid(&dir);
    let attach = |name: &'static str| {
        // A folder of its own, which it removes as it ends: the server's guard removes the test's.
        let client = dir.join(name);
        std::fs::create_dir_all(&client).unwrap();
        let mut cmd = tmux(&dir);
        cmd.args(["attach-session", "-t", "taskman"]);
        let tui = Tui::start(name, &client, cmd, LIMIT);
        tui.wait_text("stub ready for ENG-1");
        // Drawn at the terminal's size, which attaching gives the window: the header on the first
        // row and the footer on the last above tmux's status line. A key sent before taskman has
        // read the resize comes with it (tests/resize.rs).
        tui.wait_for("taskman drawn at the terminal's size", |s| {
            common::find(s, "taskman v").filter(|&(_, r)| r == 0)?;
            let footer = |text| common::find(s, text).filter(|&(_, r)| r == 38);
            footer("menu").or_else(|| footer("Detach with"))
        });
        tui
    };
    let clients = || {
        let out = tmux(&dir).args(["list-clients", "-F", "#{client_pid}"]).output().unwrap();
        stdout(&out).lines().map(|l| l.parse::<u32>().unwrap()).collect::<Vec<_>>()
    };
    // By what it runs, as a version may list a key that isn't bound without failing.
    let bound = || {
        let out = tmux(&dir).args(["list-keys", "-T", "root", "d"]).output().unwrap();
        stdout(&out).contains("@taskman-detach")
    };
    let mut one = attach("detach-one");
    one.step("the quit dialog");
    one.send(b"\x01");
    one.wait_text("press a command key");
    one.send(b"q");
    one.wait_text("taskman keeps running");
    // Said once a terminal is attached: by its first key at the latest. Waited for before the
    // second terminal attaches, while the toast is surely still up.
    one.wait_text("Detach with ctrl+a q, then d");
    let mut two = attach("detach-two");
    wait_for(&dir, "both terminals attached", || clients().len() == 2);
    let session = common::stubs(&dir);
    assert_eq!(session.len(), 1, "{session:?}");
    wait_for(&dir, "d bound", bound);
    let last_active = || {
        let out = tmux(&dir).args(["display-message", "-p", "#{client_pid}"]).output().unwrap();
        stdout(&out).trim().parse::<u32>().ok()
    };
    one.send(b"d");
    wait_for(&dir, "the dialog closed", || {
        let screen = tmux(&dir).args(["capture-pane", "-p", "-t", "taskman"]).output();
        !stdout(&screen.unwrap()).contains("taskman keeps running")
    });
    assert_eq!(last_active(), Some(one.child.id()));
    // Before taskman detaches, the other terminal's mouse moves over the window: it's now the
    // client tmux last saw active, which a bare `detach-client` would take for the one to detach
    // (as tmux does here, run with no client of its own).
    two.send(b"\x1b[<35;20;10M");
    wait_for(&dir, "the other terminal last active", || last_active() == Some(two.child.id()));
    std::fs::write(&go, "").unwrap();
    one.step("detached");
    one.wait_exit();
    assert_eq!(clients(), [two.child.id()]);
    wait_for(&dir, "d unbound", || !bound());
    assert!(running(pane) && alive(&dir).exists());
    assert!(session.iter().all(|&pid| running(pid)), "the session stopped");
    two.wait_until("the dialog closed", || !two.text().contains("taskman keeps running"));

    // Enter quits, as outside the service.
    two.step("quit");
    two.send(b"\x01");
    two.wait_text("press a command key");
    two.send(b"q");
    two.wait_text("taskman keeps running");
    two.send(b"\r");
    two.wait_exit();
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    // As on ctrl+a q: saved, the heartbeat removed.
    assert!(!alive(&dir).exists());
    wait_for(&dir, "taskman's process to end", || ended_process(pane));
}

/// A tmux for the supervisor in `dir`, first on its PATH (`Noting::path`, its `--path`), that
/// notes each call the supervisor makes (`Noting::log`), then runs the real one.
struct Noting {
    path: String,
    log: PathBuf,
    /// The socket the supervisor's server should be on, as tmux names it: by its real path.
    sock: PathBuf,
    env: Vec<(&'static str, String)>,
}

impl Noting {
    /// `env`, for `supervisor_with`.
    fn env(&self) -> Vec<(&str, &str)> {
        self.env.iter().map(|(k, v)| (*k, v.as_str())).collect()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

const NOTING_TMUX: &str = r#"#!/bin/sh
# taskman in the pane calls tmux too (for its prefix), through its TMUX; the supervisor has none.
[ -z "$TMUX" ] && printf '%s\n' "$*" >> "$NOTE_LOG"
exec "$NOTE_REAL" "$@"
"#;

fn noting_tmux(dir: &Path) -> Noting {
    let real = Command::new("sh").args(["-c", "command -v tmux"]).output().unwrap();
    let real = stdout(&real).trim().to_string();
    let folder = dir.join("tmux");
    std::fs::create_dir_all(&folder).unwrap();
    // SAFETY: getuid reads no memory and can't fail.
    let uid = unsafe { libc::getuid() };
    let sock = std::fs::canonicalize(&folder).unwrap().join(format!("tmux-{uid}/taskman-dev"));
    let wrap = dir.join("wrap");
    std::fs::create_dir_all(&wrap).unwrap();
    script(&wrap, "tmux", NOTING_TMUX);
    let log = dir.join("tmux-calls");
    let env = vec![("NOTE_LOG", log.to_str().unwrap().to_string()), ("NOTE_REAL", real)];
    let path = format!("{}:/usr/bin:/bin", wrap.display());
    Noting { path, log, sock, env }
}

#[test]
fn the_supervisor_names_its_server_by_its_socket() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-socket-calls");
    let noting = noting_tmux(&dir);
    let (child, _server) = supervisor_with(&dir, &["--path", &noting.path], &noting.env());
    drawn(&dir, &child);
    let pid = pane_pid(&dir);
    wait_for(&dir, "taskman to catch signals", || catches_sigterm(pid.cast_unsigned()));
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    let calls = noting.calls();
    let calls: Vec<&str> = calls.lines().collect();
    assert!(calls.iter().any(|c| c.contains("new-session")), "{calls:#?}");
    assert!(calls.iter().any(|c| c.ends_with("kill-server")), "{calls:#?}");
    // Every one, the start included, but asking its version.
    let by_socket = format!("-S {} ", noting.sock.display());
    assert!(calls.iter().all(|c| *c == "-V" || c.starts_with(&by_socket)), "{calls:#?}");
}

/// Starts the supervisor in `dir` with `TMUX_TMPDIR` set to `tmpdir`, checks its server runs on
/// the socket tmux reckons from that (`sock`), then stops it.
fn starts_and_stops_on(
    dir: &Path,
    tmpdir: &std::ffi::OsStr,
    sock: &Path,
    env: &[(&str, &std::ffi::OsStr)],
) {
    let mut all = vec![("TMUX_TMPDIR", tmpdir)];
    all.extend_from_slice(env);
    let (child, _server) = supervisor_with_os(dir, &[], &all);
    wait_for(dir, "the server on its socket", || {
        tmux_at(sock).args(["has-session", "-t", "taskman"]).status().is_ok_and(|s| s.success())
    });
    let pid = {
        let out = tmux_at(sock).args(["display-message", "-p", "#{pane_pid}"]).output();
        stdout(&out.unwrap()).trim().parse::<i32>().unwrap()
    };
    wait_for(dir, "taskman to catch signals", || catches_sigterm(pid.cast_unsigned()));
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(dir, child);
    assert_eq!(code, Some(0), "{err}");
    let listening = std::os::unix::net::UnixStream::connect(sock).is_ok();
    assert!(!listening, "its server runs on");
}

#[test]
fn a_socket_folder_whose_name_isnt_text_starts_and_stops() {
    use std::os::unix::ffi::OsStrExt;
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-socket-odd");
    // Not UTF-8, so tmux can't print it as it is (3.4 writes `\377`, without a UTF-8 locale `_`),
    // and no UTF-8 locale.
    let folder = dir.join(std::ffi::OsStr::from_bytes(b"t\xff"));
    std::fs::create_dir_all(&folder).unwrap();
    // SAFETY: getuid reads no memory and can't fail.
    let sock = folder.join(format!("tmux-{}/taskman-dev", unsafe { libc::getuid() }));
    let c = std::ffi::OsStr::new("C");
    starts_and_stops_on(&dir, folder.as_os_str(), &sock, &[("LC_ALL", c), ("LANG", c)]);
}

#[test]
fn a_tmux_tmpdir_that_isnt_there_is_no_reason_not_to_start() {
    if !tmux_here() {
        return;
    }
    // tmux takes /tmp's then, as the service's tmux does: here the stand-in for it that every
    // test process has (`TASKMAN_TEST_TMUX_TMP`), not the developer's own.
    let dir = scratch_dir("service-tmpdir-gone");
    // SAFETY: getuid reads no memory and can't fail.
    let sock = dir.join(format!("tmp/tmux-{}/taskman-dev", unsafe { libc::getuid() }));
    starts_and_stops_on(&dir, dir.join("gone").as_os_str(), &sock, &[]);
}

#[test]
fn a_server_a_killed_supervisor_left_is_stopped_at_the_next_start() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-killed-left");
    let (child, _first) = supervisor(&dir, &[]);
    drawn(&dir, &child);
    let left = server_pid(&dir);
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGKILL) };
    let (code, _) = ended(&dir, child);
    assert_eq!(code, None, "killed");
    assert!(!ended_process(left), "the server went with it");
    let (child, _second) = supervisor(&dir, &[]);
    // Its own server, not the one left: the heartbeat that one's taskman wrote may still be there.
    wait_for(&dir, "a server of its own", || {
        let out = tmux(&dir).args(["display-message", "-p", "#{pid}"]).output().unwrap();
        stdout(&out).trim().parse::<i32>().is_ok_and(|pid| pid != left)
    });
    drawn(&dir, &child);
    assert!(ended_process(left), "the server left runs on");
    // SAFETY: as above.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("a tmux server from before (the service was killed)"), "{err}");
}

#[test]
fn a_crash_ends_it_as_a_failure() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-crash");
    let (child, _server) = supervisor(&dir, &[]);
    let pid = pane_pid(&dir);
    // SAFETY: as above.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("taskman service: taskman crashed or was killed (a crash is"), "{err}");
    assert_eq!(stop_record(&dir), None);
    assert!(!tmux(&dir).args(["has-session"]).output().unwrap().status.success());
}

#[test]
fn a_signal_from_elsewhere_is_a_failure() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-signal");
    let (child, _server) = supervisor(&dir, &[]);
    let pid = pane_pid(&dir);
    wait_for(&dir, "taskman to catch signals", || catches_sigterm(pid.cast_unsigned()));
    // As systemd stopping a scope tmux moved the pane into, after one CLI was killed for memory.
    // SAFETY: as above.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("taskman service: taskman ended without saying why"), "{err}");
    // It quit as on a signal, saving: only the service didn't count it as one.
    assert!(!alive(&dir).exists());
}

#[test]
fn the_tmux_server_ending_is_a_failure() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-server");
    let (child, _server) = supervisor(&dir, &[]);
    // Killed while taskman starts, the server is a failed start instead.
    drawn(&dir, &child);
    // SAFETY: as above.
    unsafe { libc::kill(server_pid(&dir), libc::SIGKILL) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("the tmux server ended, and taskman with it"), "{err}");
    assert!(err.contains("taskman service: tmux's server was killed by signal 9"), "{err}");
}

#[test]
fn the_tmux_server_is_the_supervisors_own_child() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-own-child");
    let (child, _server) = supervisor(&dir, &[]);
    drawn(&dir, &child);
    let server = server_pid(&dir).cast_unsigned();
    // `drawn` saw it as the supervisor's one child; and in its process group, which launchd ends
    // with the supervisor.
    assert_eq!(group(server), group(child.id()));
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    // Ended by the supervisor, so nothing about how it ended goes to the journal.
    assert!(!err.contains("tmux's server"), "{err}");
}

#[test]
fn a_server_that_wont_stop_on_the_socket_is_refused() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-wont-stop");
    // Something on the socket that takes connections and no tmux command: kill-server can't
    // stop it, and tmux -D would join it.
    let sock = socket(&dir);
    std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
    std::fs::set_permissions(
        sock.parent().unwrap(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            drop(conn);
        }
    });
    let (child, _server) = supervisor(&dir, &[]);
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("the service's socket, takes connections and didn't stop"), "{err}");
    assert!(!alive(&dir).exists(), "taskman started");
}

#[test]
fn a_server_that_cant_make_its_socket_is_a_failed_start() {
    if !tmux_here() {
        return;
    }
    // SAFETY: geteuid reads no memory and can't fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("root writes in any folder: skipping");
        return;
    }
    let dir = scratch_dir("service-no-socket");
    // A socket folder tmux would use, but can't write in: tmux 3.3 and later say so and exit;
    // 3.2 runs on without a word, until the supervisor stops waiting for it.
    let folder = socket(&dir).parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&folder).unwrap();
    let mode =
        |m| std::fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(m));
    mode(0o500).unwrap();
    let (child, _server) = supervisor_with(&dir, &[], &[("TASKMAN_TEST_LISTEN_MS", "5000")]);
    let (code, err) = ended(&dir, child);
    mode(0o700).unwrap();
    assert_eq!(code, Some(1), "{err}");
    let version = Command::new("tmux").arg("-V").output().unwrap();
    if stdout(&version).starts_with("tmux 3.2") {
        assert!(err.contains("tmux's server never listened on "), "{err}");
    } else {
        assert!(err.contains("taskman service: tmux: error creating "), "{err}");
        assert!(err.contains("tmux's server exited with 1 as it started"), "{err}");
    }
}

#[test]
fn what_tmux_says_as_it_fails_reaches_the_journal() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-tmux-says");
    // A socket path longer than a socket's address holds (108 bytes on Linux): tmux -D says so
    // and exits, before it's a server, and the supervisor's start client fails as it does, with no
    // second try.
    let long = dir.join("tmux").join("x".repeat(110));
    std::fs::create_dir_all(&long).unwrap();
    let (child, _server) = supervisor_with_os(&dir, &[], &[("TMUX_TMPDIR", long.as_os_str())]);
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("taskman service: tmux: error connecting to "), "{err}");
    // Whichever is seen first: the server gone, or the client's words for the same failure.
    let start_failed = err.contains("tmux's server exited with 1 as it started")
        || err.contains("tmux didn't start taskman: error connecting to ");
    assert!(start_failed, "{err}");
}

#[test]
fn a_failed_start_says_why_in_the_journal() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-bad-config");
    std::fs::write(dir.join("config.json"), "{ not json").unwrap();
    let (child, _server) = supervisor(&dir, &[]);
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("taskman service: taskman couldn't start: "), "{err}");
    assert!(err.contains("config.json"), "{err}");
}

#[test]
fn waits_for_a_killed_services_taskman_and_stops_when_asked() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-leftover");
    // The service's taskman, still quitting after its supervisor and server were killed: it holds
    // the state folder, and the lock file names it.
    let holder = ServiceTaskman::start(&dir);
    let start = Instant::now();

    // Asked to stop while it waits, it stops without starting another.
    let (child, _server) = supervisor(&dir, &[]);
    let id = child.id();
    wait_for(&dir, "the supervisor to catch signals", || catches_sigterm(id));
    // SAFETY: as above.
    unsafe { libc::kill(i32::try_from(id).unwrap(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    assert!(start.elapsed() < Duration::from_secs(25), "it waited for the lock");
    assert_eq!(stop_record(&dir).as_deref(), Some("0123456789abcdef\n"));
    assert!(!tmux(&dir).args(["has-session"]).output().unwrap().status.success());

    // Otherwise it starts once that taskman has gone.
    let (child, _server) = supervisor(&dir, &[]);
    let id = child.id();
    wait_for(&dir, "the supervisor to catch signals", || catches_sigterm(id));
    drop(holder);
    pane_pid(&dir);
    // SAFETY: as above.
    unsafe { libc::kill(i32::try_from(id).unwrap(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
}

#[test]
fn a_quit_ends_it_cleanly() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-quit");
    // A stop of an earlier start, forgotten as this one starts.
    std::fs::create_dir_all(dir.join("state/taskman")).unwrap();
    std::fs::write(dir.join("state/taskman/service-stopped-run"), "0123456789abcdef\n").unwrap();
    let (child, _server) = supervisor(&dir, &[]);
    let pid = pane_pid(&dir);
    assert_eq!(stop_record(&dir), None);
    let screen =
        || stdout(&tmux(&dir).args(["capture-pane", "-p", "-t", "taskman"]).output().unwrap());
    // Once it draws, so the keys reach it rather than the terminal queries it starts with.
    wait_for(&dir, "taskman to draw", || screen().contains("taskman"));
    assert!(
        tmux(&dir).args(["send-keys", "-t", "taskman", "C-a", "q"]).status().unwrap().success()
    );
    wait_for(&dir, "the quit dialog", || screen().contains("Quit taskman?"));
    assert!(tmux(&dir).args(["send-keys", "-t", "taskman", "Enter"]).status().unwrap().success());
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(err, "");
    assert!(!alive(&dir).exists());
    // A quit is no stop: attach leaves it stopped.
    assert_eq!(stop_record(&dir), None);
    wait_for(&dir, "taskman's process to end", || ended_process(pid));
}

#[test]
fn finds_tmux_on_the_path_install_recorded() {
    if !tmux_here() {
        return;
    }
    // tmux only on the recorded PATH, as Homebrew's on a Mac whose login shell doesn't set it up:
    // the supervisor finds it there for all it does, its quit's kill-server included.
    let dir = scratch_dir("service-tmux-path");
    let tmux_bin = Command::new("sh").args(["-c", "command -v tmux"]).output().unwrap();
    let folder = Path::new(stdout(&tmux_bin).trim()).parent().unwrap().display().to_string();
    let bare = common::stub_tools(&dir).display().to_string();
    let (child, _server) =
        supervisor_with(&dir, &["--path", &format!("{folder}:/bin")], &[("PATH", &bare)]);
    let pid = pane_pid(&dir);
    let screen =
        || stdout(&tmux(&dir).args(["capture-pane", "-p", "-t", "taskman"]).output().unwrap());
    wait_for(&dir, "taskman to draw", || screen().contains("taskman"));
    assert!(
        tmux(&dir).args(["send-keys", "-t", "taskman", "C-a", "q"]).status().unwrap().success()
    );
    wait_for(&dir, "the quit dialog", || screen().contains("Quit taskman?"));
    assert!(tmux(&dir).args(["send-keys", "-t", "taskman", "Enter"]).status().unwrap().success());
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    wait_for(&dir, "taskman's process to end", || ended_process(pid));
    // No server left with a dead pane, which the next start would collide with.
    assert!(!tmux(&dir).arg("list-sessions").output().unwrap().status.success());
}

#[test]
fn a_stop_is_bounded() {
    if !tmux_here() {
        return;
    }
    // A taskman that doesn't quit (one ignoring stops): asked again, then its server stopped, within
    // the time the manager gives the supervisor, scaled down.
    let dir = scratch_dir("service-stop-bounded");
    let env = [("TASKMAN_TEST_STOP_MS", "2000"), ("TASKMAN_TEST_PANE_IGNORES_STOPS", "1")];
    let (child, _server) = supervisor_with(&dir, &[], &env);
    let pid = pane_pid(&dir);
    wait_for(&dir, "taskman to ignore SIGTERM", || ignores_sigterm(pid));
    let id = i32::try_from(child.id()).unwrap();
    // SAFETY: as above.
    unsafe { libc::kill(id, libc::SIGTERM) };
    let started = Instant::now();
    let (code, err) = ended(&dir, child);
    let took = started.elapsed();
    // SAFETY: as above.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("taskman is still quitting after 1s: asking it again"), "{err}");
    assert!(err.contains("taskman didn't quit in 2s: stopping its tmux server"), "{err}");
    assert!(took >= Duration::from_millis(1900) && took < Duration::from_secs(15), "{took:?}");
    assert!(!tmux(&dir).arg("list-sessions").output().unwrap().status.success());
    wait_for(&dir, "taskman's process to end", || ended_process(pid));
}

#[test]
fn another_taskman_on_the_state_is_held_not_restarted() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-held");
    // The lock a taskman started by hand holds.
    let state = dir.join("state/taskman");
    std::fs::create_dir_all(&state).unwrap();
    let lock = std::fs::File::create(state.join("lock")).unwrap();
    // SAFETY: flock on a file this test holds open.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    let (child, _server) = supervisor(&dir, &[]);
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(75), "{err}");
    assert!(err.contains("another taskman is already running"), "{err}");
    drop(lock);
}

// ---- taskman attach -------------------------------------------------------------------------

fn attach(dir: &Path, env: &[(&str, &str)]) -> Output {
    let mut cmd = taskman(dir);
    cmd.env("TASKMAN_TEST_SYSTEMD", "yes").env("XDG_RUNTIME_DIR", dir.join("run"));
    cmd.env_remove("TMUX").envs(env.iter().copied());
    cmd.arg("attach").output().unwrap()
}

/// A fake systemd with taskman's unit installed, its calls so far forgotten.
fn installed(dir: &Path) {
    fake_systemd(dir);
    assert!(service(dir, &["install"]).status.success());
    std::fs::remove_file(dir.join("calls")).unwrap();
}

/// The calls that change something or attach, without the `show`s and `has-session`s.
fn acts(dir: &Path) -> Vec<String> {
    let watching = |c: &String| c.contains(" show") || c.contains("has-session");
    let sock = dir.join(format!("tmp/tmux-{}/taskman-dev", uid())).display().to_string();
    calls(dir).into_iter().filter(|c| !watching(c)).map(|c| c.replace(&sock, "SOCK")).collect()
}

fn uid() -> u32 {
    // SAFETY: getuid reads no memory and can't fail.
    unsafe { libc::getuid() }
}

#[test]
fn attach_attaches_to_the_running_service() {
    let dir = scratch_dir("attach-running");
    installed(&dir);
    let out = attach(&dir, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "attached; TMUX=unset\n");
    assert_eq!(acts(&dir), ["tmux -N -S SOCK attach-session -t taskman"]);
}

#[test]
fn attach_starts_a_stopped_service_first() {
    let dir = scratch_dir("attach-stopped");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "failed").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    let out = attach(&dir, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "Started taskman in the background.\nattached; TMUX=unset\n");
    assert_eq!(
        acts(&dir),
        [
            "systemctl --user reset-failed taskman.service",
            "systemctl --user start taskman.service",
            "tmux -N -S SOCK attach-session -t taskman",
        ]
    );
}

#[test]
fn attach_asks_tmux_nothing_until_the_services_taskman_holds_the_state() {
    let dir = scratch_dir("attach-not-ready");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "failed").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    // A supervisor that never gets as far as starting taskman.
    std::fs::write(dir.join("sd/no-serve"), "").unwrap();
    common::unserve(&dir.join("sd"));
    let out = attach(&dir, &[("TASKMAN_TEST_ATTACH_WAIT_MS", "1000")]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("its tmux session isn't there"), "{}", stderr(&out));
    // Not even a look: it could be the first client of a server the supervisor is starting.
    let tmux: Vec<_> = calls(&dir).into_iter().filter(|c| c.starts_with("tmux ")).collect();
    assert!(tmux.is_empty(), "{tmux:?}");
}

#[test]
fn attach_says_when_the_service_stops_as_it_starts() {
    let dir = scratch_dir("attach-stops");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "inactive").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    std::fs::write(dir.join("sd/start-stops"), "").unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("the taskman service stopped as it started: stopped"),
        "{}",
        stderr(&out)
    );
    assert!(!acts(&dir).iter().any(|c| c.contains("attach-session")));
}

#[test]
fn attach_without_the_service_says_how_to_set_it_up() {
    let dir = scratch_dir("attach-none");
    fake_systemd(&dir);
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("taskman service install sets it up and starts it"),
        "{}",
        stderr(&out)
    );
    assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));
}

#[test]
fn attach_in_tmux() {
    let dir = scratch_dir("attach-in-tmux");
    installed(&dir);
    // SAFETY: getuid reads no memory and can't fail.
    let uid = unsafe { libc::getuid() };
    // Sockets in the test's own folder, so nothing that follows TMUX meets a real server.
    let ours = format!("{},4321,0", dir.join(format!("tmux/tmux-{uid}/taskman-dev")).display());
    let out = attach(&dir, &[("TMUX", &ours)]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("You're attached to it already."), "{}", stdout(&out));
    // In another tmux: not nested unasked, but `TMUX=` nests it.
    let theirs = format!("{},4321,0", dir.join(format!("tmux/tmux-{uid}/default")).display());
    let out = attach(&dir, &[("TMUX", &theirs)]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("nest the service's tmux in it with: TMUX= taskman attach"));
    assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));
    let out = attach(&dir, &[("TMUX", "")]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "attached; TMUX=unset\n");
}

#[test]
fn attach_leaves_another_taskman_on_the_state_alone() {
    let dir = scratch_dir("attach-held");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "inactive").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    common::unserve(&dir.join("sd"));
    std::fs::create_dir_all(dir.join("state/taskman")).unwrap();
    let lock = std::fs::File::create(dir.join("state/taskman/lock")).unwrap();
    // SAFETY: flock on a file this test holds open.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    let said = stderr(&out);
    assert!(
        said.contains(
            "another taskman is running on the same state, so the service's can't start: quit \
             that one (ctrl+a q)"
        ),
        "{said}"
    );
    assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));
    drop(lock);
}

/// A process holding the state folder's lock as the service's taskman does: started with
/// `--service-pane`, its pid in the lock file. Killed when dropped.
struct ServiceTaskman(Child);

impl ServiceTaskman {
    fn start(dir: &Path) -> Self {
        Self::start_with(dir, &[])
    }

    /// With `env`, as a pane's `TMUX` is.
    fn start_with(dir: &Path, env: &[(&str, &str)]) -> Self {
        Self::hold(dir, env, "--service-pane")
    }

    /// A taskman started by hand, not the service's.
    fn by_hand(dir: &Path) -> Self {
        Self::hold(dir, &[], "--by-hand")
    }

    fn hold(dir: &Path, env: &[(&str, &str)], arg: &str) -> Self {
        // In place of the fake systemd's.
        common::unserve(&dir.join("sd"));
        let state = dir.join("state/taskman");
        std::fs::create_dir_all(&state).unwrap();
        let code = r#"open(my $f, ">", "lock") or die; flock($f, 2) or die;
            select((select($f), $| = 1)[0]); print $f $$; sleep 30"#;
        let holder = Command::new("perl")
            .args(["-e", code, "--", arg])
            .env_remove("TMUX")
            .envs(env.iter().copied())
            .current_dir(&state)
            .spawn()
            .unwrap();
        let lock = state.join("lock");
        // Taken, and its pid written, which is how taskman tells whose it is.
        wait_for(dir, "the lock to be taken", || {
            let shared = Command::new("flock").args(["-n", "-s"]).arg(&lock).arg("true").status();
            shared.is_ok_and(|s| !s.success())
                && std::fs::read_to_string(&lock).is_ok_and(|pid| !pid.is_empty())
        });
        Self(holder)
    }
}

impl Drop for ServiceTaskman {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn taskman_by_hand_points_to_the_service() {
    let dir = scratch_dir("service-by-hand");
    let _service = ServiceTaskman::start(&dir);
    let out = taskman(&dir).env_remove("TMUX").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "taskman: it's running in the background already, as a service: attach to it with: \
         taskman attach\n"
    );
    // SAFETY: as above.
    let uid = unsafe { libc::getuid() };
    let tmux = format!("{},1,0", dir.join(format!("tmux/tmux-{uid}/taskman-dev")).display());
    let out = taskman(&dir).env("TMUX", tmux).output().unwrap();
    assert!(stderr(&out).contains("it runs in this tmux already"), "{}", stderr(&out));
}

#[test]
fn attach_waits_for_a_restart() {
    let dir = scratch_dir("attach-restart");
    installed(&dir);
    // Restarting after a crash: still activating at the first look, the session on the fourth.
    std::fs::write(dir.join("sd/active"), "activating").unwrap();
    std::fs::write(dir.join("sd/active-next"), "activating").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    std::fs::write(dir.join("sd/session-after"), "4").unwrap();
    let out = attach(&dir, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).ends_with("attached; TMUX=unset\n"), "{}", stdout(&out));
    // Started by attach, and activating at the next look.
    let dir = scratch_dir("attach-restart-start");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "inactive").unwrap();
    std::fs::write(dir.join("sd/start-activating"), "").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    std::fs::write(dir.join("sd/session-after"), "4").unwrap();
    let out = attach(&dir, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).ends_with("attached; TMUX=unset\n"), "{}", stdout(&out));
    let shown = calls(&dir);
    let looks = shown.iter().filter(|c| c.contains("show taskman.service")).count();
    assert!(looks >= 3, "{shown:?}");
}

#[test]
fn attach_gives_up_on_a_session_that_never_comes() {
    let dir = scratch_dir("attach-timeout");
    installed(&dir);
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    std::fs::write(dir.join("sd/session-after"), "1000000").unwrap();
    let out = attach(&dir, &[("TASKMAN_TEST_ATTACH_WAIT_MS", "300")]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("the taskman service runs, but its tmux session isn't there"),
        "{}",
        stderr(&out)
    );
    // A state folder the service doesn't share: where to set it (the login file of the shell
    // running the tests), and how to start it afresh.
    let said = stderr(&out);
    assert!(
        said.contains("the service has a different state folder from this shell's: set it in ~/."),
        "{said}"
    );
    assert!(
        said.contains(
            " too. Then start the service afresh: attach to it with: tmux -N -L taskman-dev \
             attach -t taskman, quit taskman there, then run taskman attach"
        ),
        "{said}"
    );
    // It was running: nothing to start.
    assert!(!acts(&dir).iter().any(|c| c.contains("start")), "{:?}", acts(&dir));
}

#[test]
fn attach_to_a_service_that_is_ending() {
    let dir = scratch_dir("attach-ending");
    installed(&dir);
    // Quit from another terminal: still active at the first look, its session already gone.
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    std::fs::write(dir.join("sd/session-after"), "1000000").unwrap();
    std::fs::write(dir.join("sd/active-next"), "inactive").unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains(
            "taskman is ending (quit in another terminal, or stopped): run taskman attach \
             again in a moment"
        ),
        "{}",
        stderr(&out)
    );
}

#[test]
fn attach_starts_the_service_while_its_last_taskman_quits() {
    let dir = scratch_dir("attach-leftover");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "inactive").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    // A killed supervisor's taskman, still quitting: the next start waits for it.
    let _service = ServiceTaskman::start(&dir);
    let out = attach(&dir, &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(acts(&dir).contains(&"systemctl --user start taskman.service".to_string()));
}

/// A copy of the taskman under test at `dir/<sub>/taskman`, for a test that needs it at a path of
/// its own, or runs it as a release (`TASKMAN_TEST_RELEASE_BUILD` goes on a copy only).
fn copy_of(dir: &Path, sub: &str) -> PathBuf {
    let program = dir.join(sub).join("taskman");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    // cp, not std::fs::copy: see tests/uninstall.rs's copy_to.
    let copied = Command::new("cp").arg(env!("CARGO_BIN_EXE_taskman")).arg(&program).status();
    assert!(copied.unwrap().success());
    program
}

/// `program` run as `taskman(dir)` is, against the fake systemd, with `args` and `env`.
fn run_copy(program: &Path, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(program);
    test_env(&mut cmd, dir);
    cmd.env("TASKMAN_TEST_SYSTEMD", "yes").env("XDG_RUNTIME_DIR", dir.join("run"));
    cmd.env_remove("TMUX").envs(env.iter().copied()).args(args).output().unwrap()
}

/// A service whose tmux has the other kind of build's name, `name`, with its unit naming the
/// taskman at `dir/<unit>/taskman`, attached to and asked of by `dir/<this>/taskman`, a release if
/// `release`: said at once rather than waited out. Returns what attach and status said, and the
/// folder the copies were in.
fn other_service(release: bool, unit: &str, this: &str) -> (String, String, PathBuf) {
    let dir = scratch_dir("other-build");
    fake_systemd(&dir);
    let installer = copy_of(&dir, unit);
    assert!(run_copy(&installer, &dir, &["service", "install"], &[]).status.success());
    std::fs::remove_file(dir.join("calls")).unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    let name = if release { "taskman-dev" } else { "taskman" };
    // Its server, beside where this taskman looks for its own: in the stand-in for /tmp.
    let folder = dir.join(format!("tmp/tmux-{}", uid()));
    std::fs::create_dir_all(&folder).unwrap();
    let _listening = std::os::unix::net::UnixListener::bind(folder.join(name)).unwrap();
    let program = if this == unit { installer } else { copy_of(&dir, this) };
    let env = [("TASKMAN_TEST_RELEASE_BUILD", if release { "1" } else { "" })];
    let begun = Instant::now();
    let out = run_copy(&program, &dir, &["attach"], &env);
    assert_eq!(out.status.code(), Some(1));
    assert!(begun.elapsed() < Duration::from_secs(5), "it waited");
    assert!(!acts(&dir).iter().any(|c| c.contains("start")), "{:?}", acts(&dir));
    let attach = stderr(&out);
    let afresh = format!("attach to it with: tmux -N -L {name} attach -t taskman, quit taskman");
    assert!(attach.contains(&afresh), "{attach}");
    let status = stdout(&run_copy(&program, &dir, &["service", "status"], &env));
    assert!(status.contains(&afresh), "{status}");
    (attach, status, dir.to_path_buf())
}

#[test]
fn attach_says_when_the_service_runs_a_release() {
    let (attach, status, dir) = other_service(false, "a", "b");
    // Each copy by its whole path: a folder above them, such as the temporary folder with its
    // random name, can end in a b.
    let shown = |copy: &str| attach.contains(dir.join(copy).to_str().unwrap());
    let runs = ", a release (its tmux is -L taskman)";
    assert!(attach.contains("the service runs ") && attach.contains(runs), "{attach}");
    assert!(shown("a/taskman") && !shown("b/taskman"), "{attach}");
    assert!(attach.contains("this taskman is a build from source: to switch, run taskman service"));
    assert!(attach.contains("; or attach with: "), "{attach}");
    assert!(status.contains("The service runs ") && status.contains(runs), "{status}");
    assert!(status.contains("which this taskman, a build from source, can't attach to"));
}

#[test]
fn attach_says_when_the_service_runs_a_build_from_source() {
    let (attach, status, _) = other_service(true, "a", "b");
    let runs = ", a build from source (its tmux is -L taskman-dev)";
    assert!(attach.contains(runs) && attach.contains("this taskman is a release: to switch"));
    assert!(status.contains(runs) && status.contains("this taskman, a release, can't"));
}

/// The service's unit names this taskman, but its tmux is from before: from a `cargo install` over
/// v0.1.51, whose tmux was always `taskman`, or `taskman service install` with this one while the
/// other ran. Starting afresh is all it takes.
#[test]
fn attach_says_when_the_services_tmux_is_from_before() {
    let (attach, status, _) = other_service(false, "a", "a");
    let before = "tmux is -L taskman, from a taskman started before this one was installed";
    assert!(attach.contains(&format!("the service's {before}: start it afresh")), "{attach}");
    assert!(status.contains(&format!("The service's {before}, so taskman attach")), "{status}");
    for said in [&attach, &status] {
        assert!(!said.contains("service install") && !said.contains("or attach with"), "{said}");
    }
}

#[test]
fn attach_says_where_the_services_tmux_is() {
    let dir = scratch_dir("attach-elsewhere");
    installed(&dir);
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    // SAFETY: getuid reads no memory and can't fail.
    let uid = unsafe { libc::getuid() };
    let folder = dir.join(format!("other/tmux-{uid}"));
    std::fs::create_dir_all(&folder).unwrap();
    let socket = folder.join("taskman-dev");
    let _listening = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let tmux = format!("{},1,0", socket.display());
    let _service = ServiceTaskman::start_with(&dir, &[("TMUX", &tmux)]);
    let here = dir.join("here");
    std::fs::create_dir_all(&here).unwrap();
    let out = attach(&dir, &[("TMUX_TMPDIR", here.to_str().unwrap())]);
    assert_eq!(out.status.code(), Some(1));
    let said = stderr(&out);
    assert!(said.contains("TMUX_TMPDIR differs"), "{said}");
    assert!(said.contains(&format!("TMUX_TMPDIR={} taskman attach", dir.join("other").display())));
    assert!(!acts(&dir).iter().any(|c| c.contains("start")), "{:?}", acts(&dir));
}

#[test]
fn needs_tmux_3_2() {
    let dir = scratch_dir("service-old-tmux");
    fake_systemd(&dir);
    std::fs::write(dir.join("sd/tmux-version"), "tmux 3.1c\n").unwrap();
    let out = service(&dir, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    let says = "needs tmux 3.2 or newer, and this is tmux 3.1c: install a newer one";
    assert!(stderr(&out).contains(says), "{}", stderr(&out));
    assert!(!dir.join("home/.config/systemd/user/taskman.service").exists());
    std::fs::remove_file(dir.join("sd/tmux-version")).unwrap();
    installed(&dir);
    std::fs::write(dir.join("sd/tmux-version"), "tmux 3.1c\n").unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains(says), "{}", stderr(&out));
}

// ---- units taskman didn't write -------------------------------------------------------------

/// What install and uninstall leave alone: they fail saying `says`, and change nothing.
fn refused(dir: &Path, says: &str) {
    for command in ["install", "uninstall"] {
        let out = service(dir, &[command]);
        assert_eq!(out.status.code(), Some(1), "{command}: {}", stdout(&out));
        assert!(stderr(&out).contains(says), "{command}: {}", stderr(&out));
    }
    let changed = calls(dir).into_iter().filter(|c| !c.contains(" show")).collect::<Vec<_>>();
    assert!(changed.is_empty(), "{changed:?}");
}

#[test]
fn leaves_a_hand_made_unit_alone() {
    let dir = scratch_dir("service-own");
    let unit = fake_systemd(&dir);
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    let mine = "[Service]\nExecStart=/usr/bin/tmux new-session -A -s taskman taskman\n";
    std::fs::write(&unit, mine).unwrap();
    refused(&dir, "taskman.service isn't a unit taskman made: rename or remove it");
    std::fs::write(dir.join("sd/active"), "active").unwrap();
    not_acted_on(&dir, "taskman.service isn't a unit taskman made");
    assert_eq!(std::fs::read_to_string(&unit).unwrap(), mine);
}

#[test]
fn leaves_a_mask_alone() {
    let dir = scratch_dir("service-mask");
    let unit = fake_systemd(&dir);
    // Masked where taskman would write it: a link to /dev/null.
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/dev/null", &unit).unwrap();
    refused(&dir, "isn't a unit taskman made");
    assert!(unit.symlink_metadata().unwrap().file_type().is_symlink());
    // Masked elsewhere.
    std::fs::remove_file(&unit).unwrap();
    std::fs::write(dir.join("sd/masked"), "").unwrap();
    refused(&dir, "taskman.service is masked: unmask it");
}

#[test]
fn leaves_another_folders_unit_alone() {
    let dir = scratch_dir("service-etc");
    fake_systemd(&dir);
    std::fs::write(dir.join("sd/etc"), "").unwrap();
    let says = "systemd runs a taskman.service from /etc/systemd/user/taskman.service that \
                taskman didn't make";
    refused(&dir, says);
    not_acted_on(&dir, says);
}

/// attach and status leave a unit taskman didn't write alone too: they say so, start nothing and
/// report nothing of it.
fn not_acted_on(dir: &Path, says: &str) {
    let out = attach(dir, &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert_eq!(stdout(&out), "");
    assert!(stderr(&out).contains(says), "{}", stderr(&out));
    // status only reads: it says it leaves the unit alone, not what to change.
    let out = service(dir, &["status"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert_eq!(stdout(&out), "");
    let said = stderr(&out);
    assert!(said.contains("that taskman didn't make ("), "{said}");
    assert!(said.contains("): leaving it alone"), "{said}");
    let changed = calls(dir).into_iter().filter(|c| !c.contains(" show")).collect::<Vec<_>>();
    assert!(changed.is_empty(), "{changed:?}");
}

#[test]
fn install_doesnt_start_the_service_while_another_taskman_runs() {
    let dir = scratch_dir("service-install-held");
    fake_systemd(&dir);
    let _hand = ServiceTaskman::by_hand(&dir);
    let out = service(&dir, &["install"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let said = stdout(&out);
    assert!(
        said.contains("Installed, but not started: another taskman is running (pid "),
        "{said}"
    );
    assert!(said.contains("Quit it (ctrl+a q), then taskman attach starts the service."), "{said}");
    assert!(!said.contains("taskman runs in the background"), "{said}");
    let calls = calls(&dir);
    assert!(calls.contains(&"systemctl --user enable taskman.service".to_string()), "{calls:?}");
    assert!(!calls.iter().any(|c| c.contains(" start ")), "{calls:?}");
}

#[test]
fn a_failed_start_leaves_lingering_as_it_was() {
    let dir = scratch_dir("service-start-fails");
    fake_systemd(&dir);
    std::fs::write(dir.join("sd/start-fails"), "").unwrap();
    let out = service(&dir, &["install"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("Job for taskman.service failed."), "{}", stderr(&out));
    assert!(!calls(&dir).iter().any(|c| c.contains("enable-linger")), "{:?}", calls(&dir));
}

#[test]
fn an_unclear_linger_answer_writes_no_note() {
    let dir = scratch_dir("service-unclear");
    let unit = fake_systemd(&dir);
    std::fs::write(dir.join("sd/unclear-linger"), "").unwrap();
    let out = service(&dir, &["install"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("It starts when this machine boots"));
    // Lingering may have been on already: uninstall mustn't turn it off.
    assert!(!std::fs::read_to_string(&unit).unwrap().contains("taskman-enabled-linger"));
}

#[test]
fn lingering_is_turned_off_again_when_the_note_cant_be_written() {
    let dir = scratch_dir("service-note");
    let unit = fake_systemd(&dir);
    // The unit folder turns read-only as lingering goes on, so the note can't be added.
    std::fs::write(dir.join("sd/lock-units"), "").unwrap();
    let out = service(&dir, &["install"]);
    let folder = unit.parent().unwrap();
    std::fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("taskman runs now, but won't start when this machine boots: "),
        "{}",
        stderr(&out)
    );
    assert_eq!(linger(&dir), "no");
    assert!(!std::fs::read_to_string(&unit).unwrap().contains("taskman-enabled-linger"));
}

// ---- taskman uninstall ----------------------------------------------------------------------

fn uninstall(dir: &Path, args: &[&str]) -> Output {
    uninstall_with(dir, args, &[])
}

fn uninstall_with(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = taskman(dir);
    cmd.env("TASKMAN_TEST_SYSTEMD", "yes").env("XDG_RUNTIME_DIR", dir.join("run"));
    cmd.envs(env.iter().copied()).arg("uninstall").args(args).output().unwrap()
}

/// A heartbeat in the state folder, as a running taskman keeps, and its saved tickets.
fn heartbeat(dir: &Path) {
    let inbox = dir.join("state/taskman/inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::write(inbox.join("alive"), "").unwrap();
    std::fs::write(dir.join("state/taskman/tickets.json"), "[]").unwrap();
}

/// The binary under test as the install script's copy in `dir`'s home, acting as a release
/// would, so `taskman uninstall` removes it.
fn release_copy(dir: &Path) -> (PathBuf, Command) {
    let program = dir.join("home/.local/bin/taskman");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    // cp, not std::fs::copy: see tests/uninstall.rs's copy_to. Then renamed over the last copy,
    // which a process that ran it may still hold ("Text file busy").
    let copied = Command::new("sh")
        .args(["-c", r#"cp "$1" "$2.tmp" && mv "$2.tmp" "$2""#, "sh"])
        .arg(env!("CARGO_BIN_EXE_taskman"))
        .arg(&program)
        .status()
        .unwrap();
    assert!(copied.success());
    let mut cmd = Command::new(&program);
    test_env(&mut cmd, dir);
    cmd.env("TASKMAN_TEST_SYSTEMD", "yes")
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("TASKMAN_TEST_RELEASE_BUILD", "1")
        .env("SHELL", "/bin/bash")
        .arg("uninstall");
    (program, cmd)
}

#[test]
fn uninstall_removes_the_service() {
    let dir = scratch_dir("uninstall-service");
    installed(&dir);
    let unit = dir.join("home/.config/systemd/user/taskman.service");
    let out = uninstall(&dir, &["--yes"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let said = stdout(&out);
    // A development build stays, so only the service goes.
    assert!(said.contains("taskman uninstall removes its background service, stopping it first: "));
    assert!(said.contains("Stopping taskman: it saves and quits as on ctrl+a q."), "{said}");
    assert!(said.contains("Removed the taskman service."), "{said}");
    assert!(!said.contains("Removed your data"), "{said}");
    assert!(!unit.exists());
    assert_eq!(linger(&dir), "no");
    assert!(acts(&dir).contains(&"systemctl --user disable --now taskman.service".to_string()));
}

#[test]
fn uninstall_stops_the_services_taskman_before_removing_its_data() {
    let dir = scratch_dir("uninstall-service-purge");
    installed(&dir);
    std::fs::write(dir.join("sd/stop-kills"), "").unwrap();
    let service = ServiceTaskman::start(&dir);
    // Its heartbeat: a taskman runs, which uninstall refuses unless it's the service's.
    let inbox = dir.join("state/taskman/inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::write(inbox.join("alive"), "").unwrap();
    let out = uninstall(&dir, &["--yes", "--purge"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("Removed the taskman service."));
    assert!(!dir.join("state/taskman").exists(), "{}", stdout(&out));
    drop(service);
}

#[test]
fn uninstall_leaves_a_unit_of_the_users_own() {
    let dir = scratch_dir("uninstall-theirs");
    let unit = fake_systemd(&dir);
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    let mine = "[Service]\nExecStart=/usr/bin/tmux new-session -A -s taskman taskman\n";
    std::fs::write(&unit, mine).unwrap();
    let out = uninstall(&dir, &["--yes"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stdout(&out).contains("background service"), "{}", stdout(&out));
    assert_eq!(std::fs::read_to_string(&unit).unwrap(), mine);
    assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));
}

#[test]
fn uninstall_wont_guess_when_systemd_doesnt_answer() {
    let dir = scratch_dir("uninstall-unreachable");
    installed(&dir);
    std::fs::write(dir.join("sd/unreachable"), "").unwrap();
    let out = uninstall(&dir, &["--yes"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("couldn't reach your user's systemd"), "{}", stderr(&out));
    assert!(dir.join("home/.config/systemd/user/taskman.service").exists());
    // The shell's config folder isn't the one the manager had at install: the passwd home's is
    // looked in too.
    let elsewhere = dir.join("elsewhere");
    let out = uninstall_with(&dir, &["--yes"], &[("XDG_CONFIG_HOME", elsewhere.to_str().unwrap())]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("The background service is installed"), "{}", stderr(&out));
    // With no unit where it would be, there's nothing to ask it about.
    let dir = scratch_dir("uninstall-unreachable-none");
    fake_systemd(&dir);
    std::fs::write(dir.join("sd/unreachable"), "").unwrap();
    assert!(uninstall(&dir, &["--yes"]).status.success());
    // Nor with a unit of the user's own there.
    let unit = dir.join("home/.config/systemd/user/taskman.service");
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::fs::write(&unit, "[Service]\nExecStart=/bin/true\n").unwrap();
    assert!(uninstall(&dir, &["--yes"]).status.success());
    assert!(unit.exists());
}

#[test]
fn uninstall_wont_run_inside_the_service() {
    use std::os::unix::fs::MetadataExt;
    let dir = scratch_dir("uninstall-inside");
    installed(&dir);
    let unit = dir.join("home/.config/systemd/user/taskman.service");
    let uid = std::fs::metadata(&dir).unwrap().uid();
    let tmux = format!("{},1234,0", dir.join(format!("tmux/tmux-{uid}/taskman-dev")).display());
    // A CLI session of the service's taskman has no TMUX, but is in the unit's cgroup.
    let cgroup = dir.join("cgroup");
    std::fs::write(&cgroup, "0::/user.slice/user@1.service/app.slice/taskman.service\n").unwrap();
    let cgroup = cgroup.to_str().unwrap();
    for env in [[("TMUX", &*tmux)], [("TASKMAN_TEST_CGROUP", cgroup)]] {
        for out in [
            uninstall_with(&dir, &["--yes"], &env),
            taskman(&dir)
                .env("TASKMAN_TEST_SYSTEMD", "yes")
                .env("XDG_RUNTIME_DIR", dir.join("run"))
                .envs(env)
                .args(["service", "uninstall"])
                .output()
                .unwrap(),
        ] {
            assert_eq!(out.status.code(), Some(1), "{env:?}");
            assert!(
                stderr(&out).contains("this shell runs inside taskman's background service"),
                "{}",
                stderr(&out)
            );
            assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));
            assert!(unit.exists());
        }
    }
}

#[test]
fn uninstall_refuses_while_a_taskman_started_by_hand_runs() {
    let dir = scratch_dir("uninstall-by-hand");
    installed(&dir);
    let _held = ServiceTaskman::by_hand(&dir);
    heartbeat(&dir);
    let out = uninstall(&dir, &["--yes", "--purge"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("taskman is running: quit it"), "{}", stderr(&out));
    assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));
    assert!(dir.join("state/taskman/tickets.json").exists());
}

#[test]
fn a_failed_stop_removes_nothing() {
    let dir = scratch_dir("uninstall-stop-fails");
    installed(&dir);
    let _service = ServiceTaskman::start(&dir);
    heartbeat(&dir);
    std::fs::write(dir.join("sd/stop-fails"), "").unwrap();
    let out = uninstall(&dir, &["--yes", "--purge"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains(
            "couldn't stop the taskman service (Job for taskman.service failed.): systemctl --user \
             status taskman says why"
        ),
        "{}",
        stderr(&out)
    );
    assert!(dir.join("home/.config/systemd/user/taskman.service").exists());
    assert!(dir.join("state/taskman/tickets.json").exists());
}

#[test]
fn uninstall_says_when_the_services_taskman_doesnt_stop() {
    let dir = scratch_dir("uninstall-still-held");
    installed(&dir);
    let _service = ServiceTaskman::start(&dir);
    heartbeat(&dir);
    let out = uninstall(&dir, &["--yes", "--purge"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("Removed the taskman service."));
    assert!(stderr(&out).contains("the service stopped, but a taskman (pid "), "{}", stderr(&out));
    assert!(dir.join("state/taskman/tickets.json").exists());
}

#[test]
fn uninstall_removes_the_program_and_the_service() {
    let dir = scratch_dir("uninstall-program-service");
    installed(&dir);
    let unit = dir.join("home/.config/systemd/user/taskman.service");
    // In a terminal, one question for both; no keeps both.
    let (program, cmd) = release_copy(&dir);
    let limit = Duration::from_secs(30);
    let mut tui = Tui::start("uninstall_removes_the_program_and_the_service", &dir, cmd, limit);
    tui.wait_text("Remove taskman (the program and its background service)? [y/N]");
    tui.send(b"n\r");
    tui.wait_text("Nothing was removed.");
    assert_eq!(tui.wait_exit().code(), Some(1));
    assert!(program.exists() && unit.exists());
    assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));

    let (program, mut cmd) = release_copy(&dir);
    let out = cmd.arg("--yes").output().unwrap();
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let said = stdout(&out);
    assert!(said.contains("taskman uninstall removes the program: ~/.local/bin/taskman"), "{said}");
    assert!(said.contains("and its background service, stopping it first: "), "{said}");
    assert!(said.contains("Removed the taskman service."), "{said}");
    assert!(!program.exists() && !unit.exists());
}

/// A unit systemd still loads from the folder the manager had at install, since moved: that's the
/// one removed.
#[test]
fn uninstall_finds_the_unit_where_systemd_loaded_it() {
    let dir = scratch_dir("uninstall-moved");
    installed(&dir);
    let unit = dir.join("home/.config/systemd/user/taskman.service");
    let old = dir.join("old/systemd/user/taskman.service");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::rename(&unit, &old).unwrap();
    std::fs::write(dir.join("sd/moved"), old.to_str().unwrap()).unwrap();
    let out = uninstall(&dir, &["--yes"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("Removed the taskman service."), "{}", stdout(&out));
    assert!(!old.exists());
}

#[test]
fn a_removed_socket_is_made_again() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-socket");
    let (child, _server) = supervisor(&dir, &[]);
    drawn(&dir, &child);
    // SAFETY: getuid reads no memory and can't fail.
    let folder = dir.join(format!("tmux/tmux-{}", unsafe { libc::getuid() }));
    // As /tmp's cleaning would: the socket, then its folder left empty.
    std::fs::remove_file(folder.join("taskman-dev")).unwrap();
    std::fs::remove_dir(&folder).unwrap();
    wait_for(&dir, "the socket to be made again", || folder.join("taskman-dev").exists());
    let mode =
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&folder).unwrap().permissions());
    assert_eq!(mode & 0o777, 0o700);
    assert!(tmux(&dir).args(["has-session", "-t", "taskman"]).status().unwrap().success());
    // SAFETY: as above.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    assert!(err.contains("tmux's socket was removed: making it again"), "{err}");
}

#[test]
fn attach_says_where_the_services_tmux_is_once_it_starts() {
    let dir = scratch_dir("attach-elsewhere-start");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "inactive").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    std::fs::write(dir.join("sd/session-after"), "1000000").unwrap();
    // The service's taskman is the test's own, started below once the service is active. The fake
    // systemd's start would start one too, after saying it's active: the two raced for the state
    // folder's lock as install's ended, and when the fake's won it held the lock for 30 seconds,
    // so attach saw a service taskman with no TMUX in it and waited.
    std::fs::write(dir.join("sd/no-serve"), "").unwrap();
    common::unserve(&dir.join("sd"));
    // SAFETY: getuid reads no memory and can't fail.
    let uid = unsafe { libc::getuid() };
    let folder = dir.join(format!("other/tmux-{uid}"));
    std::fs::create_dir_all(&folder).unwrap();
    let socket = folder.join("taskman-dev");
    let _listening = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let tmux = format!("{},1,0", socket.display());
    // The service's taskman, once attach has started the service.
    let started = {
        let dir = dir.to_path_buf();
        std::thread::spawn(move || {
            wait_for(&dir, "the service to start", || {
                std::fs::read_to_string(dir.join("sd/active")).is_ok_and(|a| a.trim() == "active")
            });
            ServiceTaskman::start_with(&dir, &[("TMUX", &tmux)])
        })
    };
    let here = dir.join("here");
    std::fs::create_dir_all(&here).unwrap();
    let begun = Instant::now();
    let out = attach(&dir, &[("TMUX_TMPDIR", here.to_str().unwrap())]);
    let _service = started.join().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout(&out).contains("Started taskman in the background."), "{}", stdout(&out));
    assert!(stderr(&out).contains("TMUX_TMPDIR differs"), "{}", stderr(&out));
    assert!(begun.elapsed() < Duration::from_secs(20));
}

#[test]
fn attach_says_why_the_service_stopped() {
    let dir = scratch_dir("attach-limit");
    installed(&dir);
    // Running, its session gone, then stopped for good after one crash too many: an auto-restart
    // refused at the limit leaves the crash's result and as many restarts as the limit allows;
    // then a start by hand the limit refused, which says start-limit-hit.
    for (result, restarts) in [("exit-code", "5"), ("start-limit-hit", "0")] {
        std::fs::write(dir.join("sd/active"), "active").unwrap();
        std::fs::write(dir.join("sd/active-next"), "failed").unwrap();
        std::fs::write(dir.join("sd/result"), result).unwrap();
        std::fs::write(dir.join("sd/restarts"), restarts).unwrap();
        let _ = std::fs::remove_file(dir.join("sd/session"));
        std::fs::write(dir.join("sd/session-after"), "1000000").unwrap();
        let out = attach(&dir, &[]);
        assert_eq!(out.status.code(), Some(1), "{result}");
        let said = stderr(&out);
        assert!(said.contains("it was started 5 times in 10 minutes"), "{result}: {said}");
    }
}

#[test]
fn attach_says_when_the_server_ends_as_it_attaches() {
    let dir = scratch_dir("attach-gone");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "active").unwrap();
    std::fs::write(dir.join("sd/attach-gone"), "").unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "taskman attach: the service's tmux ended as this attached (error connecting to \
         /tmp/tmux-1000/taskman (No such file or directory)): run taskman attach again\n"
    );
}

/// What systemd says that stops it is said as it is, not as systemd not answering.
#[test]
fn uninstall_says_why_it_wont_remove_the_service() {
    let dir = scratch_dir("uninstall-masked");
    installed(&dir);
    std::fs::write(dir.join("sd/masked"), "").unwrap();
    let out = uninstall(&dir, &["--yes"]);
    assert_eq!(out.status.code(), Some(1));
    let said = stderr(&out);
    assert!(said.contains("taskman.service is masked: unmask it"), "{said}");
    assert!(!said.contains("needs your user's systemd"), "{said}");
    assert!(dir.join("home/.config/systemd/user/taskman.service").exists());
}

/// A server that ends while attached ends attach with tmux's own word for it: quietly with 0 after
/// a quit or a stop, and with 1 and a line after a crash, which systemd restarts or gives up on.
#[test]
fn attach_ends_quietly_with_the_service() {
    let dir = scratch_dir("attach-ends");
    installed(&dir);
    std::fs::write(dir.join("sd/attach-ends"), "").unwrap();
    // The unit as the server ends (`then`, its SubState `sub`) and at the next look (`next`).
    let ends = |then: Option<&str>, sub: &str, next: Option<&str>| {
        std::fs::write(dir.join("sd/active"), "active").unwrap();
        std::fs::write(dir.join("sd/session"), "").unwrap();
        std::fs::write(dir.join("sd/sub"), sub).unwrap();
        for (file, state) in [("attach-active", then), ("attach-active-next", next)] {
            match state {
                Some(state) => std::fs::write(dir.join("sd").join(file), state).unwrap(),
                None => drop(std::fs::remove_file(dir.join("sd").join(file))),
            }
        }
        let out = attach(&dir, &[]);
        assert_eq!(stdout(&out), "[server exited]\n");
        out
    };
    let unexpected = |out: &Output| {
        assert_eq!(out.status.code(), Some(1));
        let said = stderr(out);
        let line =
            "taskman in the background ended unexpectedly: journalctl --user -u taskman says why";
        assert!(said.contains(line), "{said}");
    };

    // A quit: taskman's end, not an error.
    let out = ends(None, "dead", None);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr(&out), "");
    // A crash: systemd starts it again after RestartSec.
    unexpected(&ends(Some("activating"), "auto-restart", None));
    // Still ending at the first look, then given up on (the start limit).
    unexpected(&ends(Some("deactivating"), "stop-sigterm", Some("failed")));
    // Started again by hand (systemctl restart): not a crash, looked past until it gives up.
    let out = ends(Some("activating"), "start", Some("active"));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr(&out), "");
}

const RESET: &str = "systemctl --user reset-failed taskman.service";
const START: &str = "systemctl --user start taskman.service";
const ATTACH: &str = "tmux -N -S SOCK attach-session -t taskman";
const STARTED: &str = "Started taskman in the background.\n";

/// A stop as attach connects, whichever way tmux puts it: started again, once, and attached to.
#[test]
fn attach_starts_a_service_stopped_as_it_attaches() {
    for saying in [None, Some("error connecting to /tmp/tmux-1000/taskman (No such file)\n")] {
        let dir = scratch_dir("attach-stopped-under");
        installed(&dir);
        std::fs::write(dir.join("sd/stops-attached"), "1").unwrap();
        if let Some(saying) = saying {
            std::fs::write(dir.join("sd/stops-saying"), saying).unwrap();
        }
        let out = attach(&dir, &[]);
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let ended = if saying.is_some() { "" } else { "[server exited]\n" };
        assert_eq!(stdout(&out), format!("{ended}{STARTED}attached; TMUX=unset\n"));
        assert_eq!(stderr(&out), "");
        assert_eq!(acts(&dir), [ATTACH, RESET, START, ATTACH]);
    }
}

/// A service that keeps being stopped is started again once, then said to have ended as ever.
#[test]
fn attach_starts_a_stopped_service_again_only_once() {
    let dir = scratch_dir("attach-stopped-twice");
    installed(&dir);
    std::fs::write(dir.join("sd/stops-attached"), "9").unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), format!("[server exited]\n{STARTED}[server exited]\n"));
    assert_eq!(acts(&dir), [ATTACH, RESET, START, ATTACH]);
}

/// Only a record of a stop of the start attached to has it started again: a quit leaves none, and
/// one of an earlier start, or that can't be read, says nothing. Nor is a stop later on undone.
#[test]
fn attach_leaves_a_service_that_wasnt_stopped_under_it() {
    let soon: &[(&str, &str)] = &[];
    let later: &[(&str, &str)] = &[("TASKMAN_TEST_ATTACH_SOON_MS", "0")];
    // The run install started is "x".
    let records = [Some(&b""[..]), Some(b"earlier\n"), Some(b"\xff\xfe"), Some(b"\n"), None];
    for (record, env) in records.map(|r| (r, if r.is_some() { soon } else { later })) {
        let dir = scratch_dir("attach-not-stopped");
        installed(&dir);
        std::fs::write(dir.join("sd/stops-attached"), "1").unwrap();
        if let Some(record) = record {
            std::fs::write(dir.join("sd/record"), record).unwrap();
        }
        let out = attach(&dir, env);
        assert_eq!(out.status.code(), Some(0), "{record:?}: {}", stderr(&out));
        assert_eq!(stdout(&out), "[server exited]\n", "{record:?}");
        assert_eq!(acts(&dir), [ATTACH], "{record:?}");
    }
}

/// uninstall disables the unit, then stops it: attach doesn't start what is being removed.
#[test]
fn attach_leaves_a_service_being_uninstalled() {
    let dir = scratch_dir("attach-uninstalled-under");
    installed(&dir);
    std::fs::write(dir.join("sd/stops-attached"), "1").unwrap();
    std::fs::write(dir.join("sd/enabled"), "disabled").unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(acts(&dir), [ATTACH]);
}

/// Shutting down, systemd refuses the start: its reason, on one line, and no second try.
#[test]
fn attach_says_why_systemd_wont_start_the_service_again() {
    let dir = scratch_dir("attach-refused");
    installed(&dir);
    std::fs::write(dir.join("sd/stops-attached"), "1").unwrap();
    let refusal = "Failed to start taskman.service: Transaction is destructive.\nSee the logs.\n";
    std::fs::write(dir.join("sd/start-refused"), refusal).unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "taskman attach: Failed to start taskman.service: Transaction is destructive. See the \
         logs.\n"
    );
    assert_eq!(acts(&dir), [ATTACH, RESET, START]);
}

/// The service stopping, its session still there. `then` runs once attach has looked at it a few
/// times: what the stop's end leaves.
fn attach_while_stopping(dir: &Path, then: impl FnOnce() + Send) -> Output {
    std::fs::write(dir.join("sd/active"), "deactivating").unwrap();
    std::thread::scope(|scope| {
        let looks =
            || calls(dir).iter().filter(|c| c.contains("show taskman.service")).count() >= 4;
        scope.spawn(move || {
            wait_for(dir, "attach to look at the service", looks);
            std::fs::remove_file(dir.join("sd/session")).unwrap();
            common::unserve(&dir.join("sd"));
            then();
            // Whole, as attach may be reading it.
            std::fs::write(dir.join("sd/active-new"), "inactive").unwrap();
            std::fs::rename(dir.join("sd/active-new"), dir.join("sd/active")).unwrap();
        });
        attach(dir, &[])
    })
}

#[test]
fn attach_waits_out_a_stop_then_starts_the_service() {
    let dir = scratch_dir("attach-stopping");
    installed(&dir);
    let out = attach_while_stopping(&dir, || {});
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let waiting = "Waiting for taskman to stop, to start it again...\n";
    assert_eq!(stdout(&out), format!("{waiting}{STARTED}attached; TMUX=unset\n"));
    // Not attached to while it was stopping.
    assert_eq!(acts(&dir), [RESET, START, ATTACH]);
}

#[test]
fn attach_waits_out_an_uninstall() {
    let dir = scratch_dir("attach-uninstalling");
    installed(&dir);
    std::fs::write(dir.join("sd/enabled"), "disabled").unwrap();
    let unit = dir.join("home/.config/systemd/user/taskman.service");
    let out = attach_while_stopping(&dir, || std::fs::remove_file(unit).unwrap());
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("taskman doesn't run in the background here yet"));
    assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));
}

/// Stopping because the user's systemd is on its way out: said at once, the stop not waited for.
#[test]
fn attach_doesnt_wait_for_a_stop_at_shutdown() {
    let dir = scratch_dir("attach-shutdown");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "deactivating").unwrap();
    std::fs::write(dir.join("sd/manager"), "stopping").unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("your user's systemd is shutting down"), "{}", stderr(&out));
    assert!(acts(&dir).is_empty(), "{:?}", acts(&dir));
}

/// Stopped before its session came: started again, once.
#[test]
fn attach_starts_a_service_stopped_as_it_starts() {
    let dir = scratch_dir("attach-stopped-starting");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "inactive").unwrap();
    std::fs::remove_file(dir.join("sd/session")).unwrap();
    std::fs::write(dir.join("sd/start-stopped"), "").unwrap();
    // The one start again is spent by then: the stop as it attaches ends it.
    std::fs::write(dir.join("sd/stops-attached"), "1").unwrap();
    let out = attach(&dir, &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), format!("{STARTED}{STARTED}[server exited]\n"));
    assert_eq!(acts(&dir), [RESET, START, RESET, START, ATTACH]);
}

/// status says why it can't read taskman's own unit, rather than that taskman didn't make it.
#[test]
fn status_says_when_the_unit_cant_be_read() {
    // SAFETY: geteuid reads no memory and can't fail.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let dir = scratch_dir("status-unreadable");
    let unit = fake_systemd(&dir);
    assert!(service(&dir, &["install"]).status.success());
    let mode = |m| std::fs::set_permissions(&unit, std::os::unix::fs::PermissionsExt::from_mode(m));
    mode(0o000).unwrap();
    let out = service(&dir, &["status"]);
    mode(0o644).unwrap();
    assert_eq!(out.status.code(), Some(1));
    let said = stderr(&out);
    assert!(said.contains("couldn't read ") && said.contains("Permission denied"), "{said}");
    assert!(!said.contains("didn't make"), "{said}");
}

/// A signal for attach alone goes to its tmux, which detaches, so no client is left drawing over
/// the shell.
#[test]
fn a_signal_to_attach_reaches_tmux() {
    let dir = scratch_dir("attach-signal");
    installed(&dir);
    std::fs::write(dir.join("sd/active"), "active").unwrap();
    std::fs::write(dir.join("sd/attach-waits"), "").unwrap();
    let mut cmd = taskman(&dir);
    cmd.env("TASKMAN_TEST_SYSTEMD", "yes").env("XDG_RUNTIME_DIR", dir.join("run"));
    cmd.env_remove("TMUX").arg("attach").stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = Reaped(cmd.spawn().unwrap());
    let child = &mut child.0;
    let pid_file = dir.join("sd/attach-pid");
    wait_for(&dir, "tmux to attach", || {
        std::fs::read_to_string(&pid_file).is_ok_and(|p| !p.trim().is_empty())
    });
    let tmux: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let until = Instant::now() + LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < until,
            "attach didn't end; tmux got {:?} and is {}; {}",
            std::fs::read_to_string(dir.join("sd/attach-signal")).ok(),
            if running(tmux) { "running" } else { "gone" },
            stuck(child.id())
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(std::fs::read_to_string(dir.join("sd/attach-signal")).unwrap(), "TERM\n");
    assert_eq!(status.code(), Some(0));
    wait_for(&dir, "tmux to end", || !running(tmux));
}

/// A child killed and waited for as it's dropped, however the test ends.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

/// Without the service, a shell that looks like it's in one (a tmux of the user's own on the
/// same socket name, a unit of theirs named taskman.service) uninstalls as usual.
#[test]
fn uninstall_looks_for_the_service_before_refusing() {
    let dir = scratch_dir("uninstall-inside-none");
    fake_systemd(&dir);
    let cgroup = dir.join("cgroup");
    std::fs::write(&cgroup, "0::/user.slice/user@1.service/app.slice/taskman.service\n").unwrap();
    let out =
        uninstall_with(&dir, &["--yes"], &[("TASKMAN_TEST_CGROUP", cgroup.to_str().unwrap())]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stderr(&out).contains("inside"), "{}", stderr(&out));
}

/// Install too takes a unit taskman wrote that systemd loads from elsewhere as its own.
#[test]
fn install_writes_the_unit_where_systemd_loads_it() {
    let dir = scratch_dir("install-moved");
    installed(&dir);
    let unit = dir.join("home/.config/systemd/user/taskman.service");
    let old = dir.join("old/systemd/user/taskman.service");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::rename(&unit, &old).unwrap();
    std::fs::write(dir.join("sd/moved"), old.to_str().unwrap()).unwrap();
    let out = service(&dir, &["install"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!unit.exists());
    assert!(
        std::fs::read_to_string(&old).unwrap().starts_with("# Made by taskman service install")
    );
}

/// A folder for the socket that others can use is left alone, said once, until it's fixed.
#[test]
fn a_socket_folder_others_can_use_is_left_alone() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-socket-folder");
    let (child, _server) = supervisor(&dir, &[]);
    drawn(&dir, &child);
    let server = server_pid(&dir);
    // SAFETY: getuid reads no memory and can't fail.
    let folder = dir.join(format!("tmux/tmux-{}", unsafe { libc::getuid() }));
    let mode =
        |m| std::fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(m));
    mode(0o755).unwrap();
    std::fs::remove_file(folder.join("taskman-dev")).unwrap();
    // Two looks or more (every 5 s), then the folder made right. A sleep, not a wait: what's
    // checked is that nothing happens meanwhile.
    std::thread::sleep(Duration::from_secs(12));
    assert!(!folder.join("taskman-dev").exists());
    mode(0o700).unwrap();
    wait_for(&dir, "the socket to be made again", || folder.join("taskman-dev").exists());
    // SAFETY: as above.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(err.matches("isn't yours alone").count(), 1, "{err}");
    assert!(err.contains("tmux's socket was removed: making it again"), "{err}");
    wait_for(&dir, "the server to end", || ended_process(server));
}

#[test]
fn a_server_its_socket_no_longer_reaches_is_stopped_too() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-socket-gone");
    let (child, _server) = supervisor(&dir, &[]);
    drawn(&dir, &child);
    let server = server_pid(&dir);
    let pid = pane_pid(&dir);
    wait_for(&dir, "taskman to catch signals", || catches_sigterm(pid.cast_unsigned()));
    // In a folder others can use, so it isn't made again: the stop's kill-server misses.
    // SAFETY: getuid reads no memory and can't fail.
    let folder = dir.join(format!("tmux/tmux-{}", unsafe { libc::getuid() }));
    std::fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::remove_file(folder.join("taskman-dev")).unwrap();
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(child.id().cast_signed(), libc::SIGTERM) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(0), "{err}");
    wait_for(&dir, "the server to end", || ended_process(server));
}

#[test]
fn a_crash_with_the_socket_gone_isnt_taken_for_the_server_ending() {
    if !tmux_here() {
        return;
    }
    let dir = scratch_dir("service-socket-gone-crash");
    let (child, _server) = supervisor(&dir, &[]);
    drawn(&dir, &child);
    let server = server_pid(&dir);
    // In a folder others can use, so it isn't made again: asked, tmux would say no server.
    // SAFETY: getuid reads no memory and can't fail.
    let folder = dir.join(format!("tmux/tmux-{}", unsafe { libc::getuid() }));
    std::fs::set_permissions(&folder, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::remove_file(folder.join("taskman-dev")).unwrap();
    // SAFETY: kill sends a signal and touches no memory.
    unsafe { libc::kill(pane_pid_of(server), libc::SIGKILL) };
    let (code, err) = ended(&dir, child);
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("taskman service: taskman crashed or was killed"), "{err}");
    assert!(!err.contains("the tmux server ended"), "{err}");
    wait_for(&dir, "the server to end", || ended_process(server));
}

/// The pid of the one child of the tmux server `server`: its pane's taskman. Read from /proc, as
/// the server's socket may be gone.
fn pane_pid_of(server: i32) -> i32 {
    let children = format!("/proc/{server}/task/{server}/children");
    let children = std::fs::read_to_string(children).unwrap();
    let mut pids = children.split_whitespace();
    let pid = pids.next().expect("the server has no child").parse().unwrap();
    assert_eq!(pids.next(), None, "{children}");
    pid
}

/// What process `pid` waits on, and who else holds its pipes: for a test that times out.
fn stuck(pid: u32) -> String {
    let mut said = Vec::new();
    for task in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        let wchan = std::fs::read_to_string(task.path().join("wchan")).unwrap_or_default();
        let stat = std::fs::read_to_string(task.path().join("stat")).unwrap_or_default();
        said.push(format!(
            "task {:?} {wchan} {}",
            task.file_name(),
            stat.split(' ').nth(2).unwrap_or("")
        ));
    }
    let pipes: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|fd| std::fs::read_link(fd.path()).ok())
        .map(|l| l.display().to_string())
        .filter(|l| l.starts_with("pipe:"))
        .collect();
    said.push(format!("pipes {pipes:?}"));
    for proc in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let name = proc.file_name().to_string_lossy().into_owned();
        if name.parse::<u32>().is_err() || name == pid.to_string() {
            continue;
        }
        let held = std::fs::read_dir(proc.path().join("fd"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .any(|l| pipes.contains(&l.display().to_string()));
        if held {
            let cmd = std::fs::read(proc.path().join("cmdline")).unwrap_or_default();
            said.push(format!(
                "{name} holds one: {}",
                String::from_utf8_lossy(&cmd).replace('\0', " ")
            ));
        }
    }
    said.join("; ")
}
