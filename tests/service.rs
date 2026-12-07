//! `taskman service install`, `uninstall` and `status` against stubs of systemctl and loginctl
//! that keep a fake user manager's state in files, so no test reaches the machine's own systemd.
//! Install writes the unit into the user manager's folder, reloads, enables and starts it, and
//! turns lingering on, noting in the unit that it did, which a reinstall keeps and uninstall
//! reads to turn it off again; status says what systemd says, and never "quit" when systemd
//! doesn't answer.
#![cfg(target_os = "linux")]

mod common;

use common::{scratch_dir, script, taskman};
use std::path::{Path, PathBuf};
use std::process::Output;

/// A fake user manager in `dir/sd`: its unit folder is `dir/home/.config/systemd/user`, and its
/// state is files there (`active`, `linger`, and `unreachable` or `refuse-linger` to fail). Every
/// call goes to `dir/calls`, a line each.
fn fake_systemd(dir: &Path) -> PathBuf {
    let sd = dir.join("sd");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&sd).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let units = dir.join("home/.config/systemd/user");
    let unit = units.join("taskman.service");
    let calls = dir.join("calls");
    let (sd, unit, calls, units) = (sd.display(), unit.display(), calls.display(), units.display());
    script(
        &bin,
        "systemctl",
        &format!(
            r#"#!/bin/sh
echo "systemctl $*" >> '{calls}'
if [ -e '{sd}/unreachable' ]; then
  echo "Failed to connect to bus: No medium found" >&2; exit 1
fi
case "$*" in
  "--user show -P UnitPath")
    echo "{units}.control /run/user/1000/systemd/user.control {units} /etc/systemd/user" ;;
  "--user show taskman.service -p "*)
    if [ -e '{unit}' ]; then
      printf 'LoadState=loaded\nActiveState=%s\nSubState=x\nResult=success\nNRestarts=0\n' \
        "$(cat '{sd}/active' 2>/dev/null || echo inactive)"
      echo "FragmentPath={unit}"
    else
      printf 'LoadState=not-found\nActiveState=inactive\nResult=success\nFragmentPath=\n'
    fi ;;
  "--user start taskman.service") echo active > '{sd}/active' ;;
  "--user disable --now taskman.service") echo inactive > '{sd}/active' ;;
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
  show-user) cat '{sd}/linger' 2>/dev/null || echo no ;;
  enable-linger)
    if [ -e '{sd}/refuse-linger' ]; then
      echo "Could not enable linger: Access denied" >&2; exit 1
    fi
    echo yes > '{sd}/linger' ;;
  disable-linger) echo no > '{sd}/linger' ;;
esac
"#
        ),
    );
    script(&bin, "tmux", "#!/bin/sh\necho 'tmux 3.4'\n");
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
    assert_eq!(linger(&dir), "yes");

    let calls = calls(&dir);
    let order: Vec<&str> =
        calls.iter().map(String::as_str).filter(|c| !c.contains(" show")).collect();
    let name =
        order.iter().find_map(|c| c.strip_prefix("loginctl enable-linger --no-ask-password "));
    assert!(name.is_some_and(|n| !n.is_empty()), "{calls:?}");
    assert_eq!(
        order[1..],
        [
            "systemctl --user daemon-reload",
            "systemctl --user enable taskman.service",
            "systemctl --user reset-failed taskman.service",
            "systemctl --user start taskman.service",
        ],
        "{calls:?}"
    );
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
            "It won't start when this machine boots until you run (Could not enable linger: \
             Access denied):\n  sudo loginctl enable-linger "
        ),
        "{said}"
    );
    assert!(!std::fs::read_to_string(&unit).unwrap().contains("taskman-enabled-linger"));
    let status = service(&dir, &["status"]);
    assert!(stdout(&status).contains("Starts at boot: no, until you run: sudo loginctl"));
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
    assert!(said.contains("PATH: the one taskman service install had, just now;"), "{said}");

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
