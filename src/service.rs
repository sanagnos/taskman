//! `taskman service`: taskman as a systemd user service on a headless Linux machine, in a tmux
//! session on a socket of its own, for the user to attach to over ssh (`taskman attach`). This file
//! holds the unit file, what `systemctl show` says about it, and the commands and supervisor built
//! on them. "A background service" in docs/design.md says why it's built this way.

#![expect(dead_code, reason = "the commands that use these come in the next commits")]

use std::path::{Path, PathBuf};

/// The unit's name, for systemctl.
pub const UNIT: &str = "taskman.service";

/// The tmux socket (`tmux -L`) the service's server listens on. One of its own, so the service
/// never joins a tmux server an ssh login started, whose processes end with that login, and
/// attaching never starts a server inside the login.
pub const SOCKET: &str = "taskman";

/// The tmux session taskman runs in, on `SOCKET`.
pub const SESSION: &str = "taskman";

/// The supervisor's exit status when another taskman holds the state folder: a restart can't
/// change that, so the unit doesn't restart on it (`RestartPreventExitStatus`). EX_TEMPFAIL.
pub const HELD: i32 = 75;

/// What status says when the service stopped with `HELD`.
const HELD_SAYS: &str =
    "stopped: another taskman was running on the same state. Quit that one, then: taskman attach";

/// The line install puts in the unit when it turned lingering on, so uninstall turns it off only
/// then: the unit file is where install's memory lives, as nothing goes into taskman's own state.
const LINGER_NOTE: &str = "# taskman-enabled-linger: yes";

/// Login shells the unit starts taskman through: those that take `-l -c` and quote as sh does.
/// Any other (fish, csh, nushell) gets `/bin/sh -l`, which reads `~/.profile`.
const POSIX_SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "mksh", "yash"];

/// The unit file for the taskman at `exe`, started through the user's login shell `shell` (from
/// passwd), so it gets the PATH a login gives and nothing of the session that installed it.
/// `enabled_linger` says install turned lingering on (`enabled_linger`). Fails for a path a unit
/// file can't hold.
pub fn unit_text(exe: &Path, shell: &Path, enabled_linger: bool) -> Result<String, String> {
    let exe = exe
        .to_str()
        .filter(|e| e.starts_with('/') && !e.chars().any(char::is_control))
        .ok_or_else(|| format!("can't run taskman from {} as a service", exe.display()))?;
    let run = format!("exec {} service run", sh_quote(exe));
    let note = if enabled_linger { format!("{LINGER_NOTE}\n") } else { String::new() };
    Ok(format!(
        "# Made by taskman service install; taskman service uninstall removes it.
{note}[Unit]
Description=taskman in tmux (attach with: taskman attach)
# Five starts in ten minutes at most: a crash restarts it, a crash loop doesn't.
StartLimitIntervalSec=10min
StartLimitBurst=5

[Service]
# The supervisor: it starts taskman in tmux, waits for it and ends with its exit status.
Type=exec
ExecStart={shell} -l -c {run}
WorkingDirectory=%h
# What the session that installed it may have left in the user manager.
UnsetEnvironment=SSH_AUTH_SOCK SSH_CONNECTION SSH_CLIENT SSH_TTY
UnsetEnvironment=DISPLAY WAYLAND_DISPLAY TMUX TMUX_PANE
# A stop signals the supervisor alone, which has taskman quit and save first.
KillMode=mixed
TimeoutStopSec=45
# One session's CLI killed for memory doesn't stop the rest.
OOMPolicy=continue
Restart=on-failure
RestartSec=10
RestartPreventExitStatus={HELD}

[Install]
WantedBy=default.target
",
        shell = login_shell(shell),
        run = systemd_quote(&run),
    ))
}

/// Whether the unit file `text` says install turned lingering on.
pub fn enabled_linger(text: &str) -> bool {
    text.lines().any(|l| l.trim_end() == LINGER_NOTE)
}

/// The shell the unit runs: `shell` when it's a POSIX one at a path that needs no quoting, as
/// systemd takes the program unquoted; `/bin/sh` otherwise.
fn login_shell(shell: &Path) -> &str {
    let posix =
        shell.file_name().and_then(|n| n.to_str()).is_some_and(|n| POSIX_SHELLS.contains(&n));
    match shell.to_str() {
        Some(s) if posix && s.starts_with('/') && s.chars().all(plain) => s,
        _ => "/bin/sh",
    }
}

/// Characters a shell word and a unit's word take as they are.
fn plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || "/._+-,:@=".contains(c)
}

/// `s` as one sh word.
fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(plain) {
        return s.into();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `s` as one word of a unit's command line (systemd.service(5), "Command lines"): double-quoted,
/// with C escapes for `\` and `"`, `%%` for a `%` (a specifier otherwise) and `$$` for a `$` (a
/// variable otherwise).
fn systemd_quote(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Where install writes the unit: the user manager's own folder for the user's units, from
/// `systemctl --user show -P UnitPath` (`unit_path`), whose `XDG_CONFIG_HOME` may not be the
/// installing shell's; `~/.config/systemd/user` when it names none in `home`.
pub fn unit_dir(unit_path: &str, home: &Path) -> PathBuf {
    unit_path
        .split_whitespace()
        .map(Path::new)
        .find(|p| p.starts_with(home) && p.ends_with("systemd/user"))
        .map_or_else(|| home.join(".config/systemd/user"), Path::to_path_buf)
}

/// The properties `systemctl show` is asked for (`Shown`).
pub const SHOW: &str =
    "LoadState,ActiveState,SubState,Result,NRestarts,ExecMainStatus,ActiveEnterTimestampMonotonic";

/// What `systemctl --user show taskman.service -p SHOW` says, read as `key=value` lines in any
/// order. `--timestamp=unix` would need systemd 251; the monotonic time works on every version.
#[derive(Debug, Default, PartialEq)]
pub struct Shown {
    pub load: String,
    pub active: String,
    pub result: String,
    pub restarts: u32,
    pub status: i32,
    /// When it last became active, in microseconds of CLOCK_MONOTONIC; 0 when it never has.
    pub since_us: u64,
}

pub fn parse_show(text: &str) -> Shown {
    let mut s = Shown::default();
    for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
        match key {
            "LoadState" => s.load = value.into(),
            "ActiveState" => s.active = value.into(),
            "Result" => s.result = value.into(),
            "NRestarts" => s.restarts = value.parse().unwrap_or(0),
            "ExecMainStatus" => s.status = value.parse().unwrap_or(0),
            "ActiveEnterTimestampMonotonic" => s.since_us = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    s
}

/// What `taskman service status` says of the unit, and its exit status, as `systemctl is-active`
/// gives them: 0 running, 3 not, 4 not installed. `now_us` is CLOCK_MONOTONIC's time.
pub fn report(s: &Shown, now_us: u64) -> (String, i32) {
    const AGAIN: &str = "taskman attach starts it again";
    const LOG: &str = "journalctl --user -u taskman says why";
    const LIMIT: &str = "stopped: it crashed 5 times in 10 minutes, so it was given up on";
    if s.load == "not-found" {
        return ("not installed: taskman service install sets it up".into(), 4);
    }
    match s.active.as_str() {
        "active" | "reloading" => {
            let mut line = "running".to_string();
            if s.since_us > 0 {
                let secs = now_us.saturating_sub(s.since_us) / 1_000_000;
                let ago = crate::util::ago_words(i64::try_from(secs).unwrap_or(i64::MAX));
                line = format!("running, started {ago}");
            }
            match s.restarts {
                0 => {}
                1 => line.push_str(" (restarted once after a crash)"),
                n => line.push_str(&format!(" (restarted {n} times after a crash)")),
            }
            (line, 0)
        }
        "activating" => ("starting".into(), 3),
        "deactivating" => ("stopping".into(), 3),
        _ if s.result == "start-limit-hit" => (format!("{LIMIT}. {LOG}; {AGAIN}"), 3),
        _ if s.result == "exit-code" && s.status == HELD => (HELD_SAYS.into(), 3),
        _ if s.result == "success" || s.result.is_empty() => {
            (format!("stopped: taskman was quit; {AGAIN}"), 3)
        }
        _ => (format!("stopped: it failed ({}). {LOG}; {AGAIN}", s.result), 3),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn unit_file() {
        let text =
            unit_text(Path::new("/home/tester/.local/bin/taskman"), Path::new("/bin/bash"), false)
                .unwrap();
        let exec = text.lines().find(|l| l.starts_with("ExecStart=")).unwrap();
        assert_eq!(
            exec,
            r#"ExecStart=/bin/bash -l -c "exec /home/tester/.local/bin/taskman service run""#
        );
        assert!(text.contains("\nKillMode=mixed\n"));
        assert!(text.contains("\nRestart=on-failure\n"));
        assert!(text.contains("\nRestartPreventExitStatus=75\n"));
        assert!(text.contains("\nWantedBy=default.target\n"));
        // StartLimit* belong in [Unit] since systemd 230; in [Service] they'd be the old names.
        let unit = &text[text.find("[Unit]").unwrap()..text.find("[Service]").unwrap()];
        assert!(unit.contains("StartLimitIntervalSec=10min") && unit.contains("StartLimitBurst=5"));
        assert!(!enabled_linger(&text));
        let noted = unit_text(Path::new("/opt/taskman"), Path::new("/bin/bash"), true).unwrap();
        assert!(enabled_linger(&noted));
        // The note is a comment, ahead of the first section.
        assert!(noted.find(LINGER_NOTE).unwrap() < noted.find("[Unit]").unwrap());
    }

    #[test]
    fn refuses_paths_a_unit_cannot_hold() {
        let bash = Path::new("/bin/bash");
        assert!(unit_text(Path::new("taskman"), bash, false).is_err());
        assert!(unit_text(Path::new("/opt/a\nb/taskman"), bash, false).is_err());
        use std::os::unix::ffi::OsStrExt;
        let not_utf8 = std::ffi::OsStr::from_bytes(b"/opt/\xff/taskman");
        assert!(unit_text(Path::new(not_utf8), bash, false).is_err());
    }

    #[test]
    fn login_shells() {
        assert_eq!(login_shell(Path::new("/usr/bin/zsh")), "/usr/bin/zsh");
        assert_eq!(login_shell(Path::new("/bin/sh")), "/bin/sh");
        // Not sh's quoting, or not `-l -c`.
        assert_eq!(login_shell(Path::new("/usr/bin/fish")), "/bin/sh");
        assert_eq!(login_shell(Path::new("/bin/tcsh")), "/bin/sh");
        // systemd takes the program unquoted.
        assert_eq!(login_shell(Path::new("/opt/my shells/bash")), "/bin/sh");
        assert_eq!(login_shell(Path::new("bash")), "/bin/sh");
        assert_eq!(login_shell(Path::new("")), "/bin/sh");
    }

    #[test]
    fn unit_folder() {
        let home = Path::new("/home/tester");
        let path = "/home/tester/.config/systemd/user.control /run/user/1000/systemd/user.control \
            /run/user/1000/systemd/transient /home/tester/.config/systemd/user /etc/systemd/user \
            /home/tester/.local/share/systemd/user /usr/lib/systemd/user";
        assert_eq!(unit_dir(path, home), Path::new("/home/tester/.config/systemd/user"));
        // The manager's own XDG_CONFIG_HOME, not the shell's.
        let moved =
            "/run/user/1000/systemd/user.control /home/tester/conf/systemd/user /etc/systemd/user";
        assert_eq!(unit_dir(moved, home), Path::new("/home/tester/conf/systemd/user"));
        assert_eq!(unit_dir("", home), Path::new("/home/tester/.config/systemd/user"));
        assert_eq!(
            unit_dir("/etc/systemd/user /home/testerx/systemd/user", home),
            Path::new("/home/tester/.config/systemd/user")
        );
    }

    const MINUTE: u64 = 60_000_000;

    fn shown(lines: &str) -> Shown {
        parse_show(lines)
    }

    #[test]
    fn reads_show_in_any_order() {
        let a = shown(
            "Result=success\nNRestarts=2\nExecMainStatus=0\nLoadState=loaded\nActiveState=active\n\
             SubState=running\nActiveEnterTimestampMonotonic=1000\n",
        );
        let b = shown(
            "ActiveEnterTimestampMonotonic=1000\nActiveState=active\nLoadState=loaded\n\
             NRestarts=2\nResult=success\nExecMainStatus=0\n",
        );
        assert_eq!(a, b);
        assert_eq!((a.restarts, a.since_us, a.active.as_str()), (2, 1000, "active"));
        // Garbage and an older systemd without a property read as the defaults.
        assert_eq!(shown("NRestarts=\nnonsense\n=\n"), Shown::default());
    }

    #[test]
    fn status_lines() {
        let now = 1000 * MINUTE;
        let report_of = |text: &str| report(&shown(text), now);
        assert_eq!(
            report_of("LoadState=not-found\nActiveState=inactive\nResult=success\n"),
            ("not installed: taskman service install sets it up".into(), 4)
        );
        let since = format!("ActiveEnterTimestampMonotonic={}\n", now - 190 * MINUTE);
        assert_eq!(
            report_of(&format!("LoadState=loaded\nActiveState=active\nNRestarts=0\n{since}")),
            ("running, started 3h ago".into(), 0)
        );
        assert_eq!(
            report_of(&format!("LoadState=loaded\nActiveState=active\nNRestarts=1\n{since}")).0,
            "running, started 3h ago (restarted once after a crash)"
        );
        assert_eq!(
            report_of("LoadState=loaded\nActiveState=active\nNRestarts=3\n").0,
            "running (restarted 3 times after a crash)"
        );
        assert_eq!(report_of("LoadState=loaded\nActiveState=activating\n"), ("starting".into(), 3));
        assert_eq!(
            report_of("LoadState=loaded\nActiveState=inactive\nResult=success\n"),
            ("stopped: taskman was quit; taskman attach starts it again".into(), 3)
        );
        let (limit, code) =
            report_of("LoadState=loaded\nActiveState=failed\nResult=start-limit-hit\n");
        assert!(limit.starts_with("stopped: it crashed 5 times in 10 minutes"), "{limit}");
        assert_eq!(code, 3);
        assert_eq!(
            report_of(
                "LoadState=loaded\nActiveState=failed\nResult=exit-code\nExecMainStatus=75\n"
            )
            .0,
            HELD_SAYS
        );
        assert_eq!(
            report_of("LoadState=loaded\nActiveState=failed\nResult=signal\nExecMainStatus=9\n").0,
            "stopped: it failed (signal). journalctl --user -u taskman says why; \
             taskman attach starts it again"
        );
    }

    /// systemd's reading of one double-quoted word of a command line, from systemd.syntax(7) and
    /// systemd.service(5): `%%` is resolved with the specifiers before the line is split, then the
    /// quotes and C escapes, then `$$`. Only what `systemd_quote` writes.
    fn systemd_unquote(word: &str) -> String {
        let word = word.replace("%%", "%");
        let inner = word.strip_prefix('"').and_then(|w| w.strip_suffix('"')).unwrap();
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.push(chars.next().unwrap()),
                '"' => panic!("an unescaped quote ends the word early: {word}"),
                c => out.push(c),
            }
        }
        out.replace("$$", "$")
    }

    /// What sh makes of `word`, by asking it.
    fn sh_unquote(word: &str) -> String {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf %s {word}")])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Any path, quotes, `%`, `$`, backslashes and spaces included, reaches sh as one word that
        /// is the path again.
        #[test]
        fn exec_start_round_trips(name in "[ -~\u{e9}\u{4e2d}]{1,24}") {
            let exe = format!("/opt/{name}/taskman");
            let text = unit_text(Path::new(&exe), Path::new("/bin/bash"), false).unwrap();
            let line = text.lines().find(|l| l.starts_with("ExecStart=")).unwrap();
            let word = line.strip_prefix("ExecStart=/bin/bash -l -c ").unwrap();
            let command = systemd_unquote(word);
            let quoted = command
                .strip_prefix("exec ")
                .and_then(|c| c.strip_suffix(" service run"))
                .unwrap();
            prop_assert_eq!(sh_unquote(quoted), exe);
        }
    }
}
