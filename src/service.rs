//! `taskman service`: taskman as a systemd user service on a headless Linux machine, in a tmux
//! session on a socket of its own, for the user to attach to over ssh (`taskman attach`). This file
//! holds the unit file, what `systemctl show` says about it, and the commands built on them.

use crate::cli::{Arg, Lexer, out};
use crate::{keys, proc};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const USAGE: &str = "Usage: taskman service install|uninstall|status

Runs taskman in the background on a Linux machine with systemd, in a tmux session that starts when
the machine boots, with nobody logged in. Attach to it over ssh with: taskman attach

  install    set it up and start it. Its sessions get this shell's PATH; run install again
             after changing it
  uninstall  stop it, as quitting taskman would, and remove it
  status     whether it runs, and since when";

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

/// What the supervisor starts taskman with, marking it as the service's: it runs as it would
/// without, and quits with `HELD` when another taskman holds the state folder.
pub const PANE_FLAG: &str = "--service-pane";

/// What systemd tells the process it starts, which would reach every pane of the tmux server and
/// every CLI in them: tmux clears only `LISTEN_*`, and a program seeing `JOURNAL_STREAM` may log as
/// if to the journal.
const SYSTEMD_ENV: &[&str] = &[
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "MANAGERPID",
    "SYSTEMD_EXEC_PID",
    "NOTIFY_SOCKET",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
];

/// How many starts systemd allows in `START_MINUTES` before it gives up on the unit, every start
/// counted (systemd.unit(5)), not only the restarts after a crash.
const START_BURST: u32 = 5;
const START_MINUTES: u32 = 10;
/// How long after a crash the unit starts again.
const RESTART_SECS: u32 = 10;

/// The line install puts in the unit when it turned lingering on, so uninstall turns it off only
/// then: the unit file is where install's memory lives, as nothing goes into taskman's own state.
const LINGER_NOTE: &str = "# taskman-enabled-linger: yes";

/// The line before the time install recorded its PATH, for status to say how old it is: a file's
/// time changes with an edit or a copy.
const PATH_NOTE: &str = "# PATH recorded at install: ";

/// Login shells the unit starts taskman through: those that take `-l -c` and quote as sh does.
/// Any other (fish, csh, nushell) gets `/bin/sh -l`, which reads `~/.profile`.
const POSIX_SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "mksh", "yash"];

/// How long a systemctl or loginctl call may take; a stop has the unit's own `TimeoutStopSec` and
/// a margin.
const CALL: Duration = Duration::from_secs(20);
const STOP: Duration = Duration::from_secs(90);

/// What the service's command line asks for besides the program: the shell it starts through and
/// the PATH it carries.
pub struct Start<'a> {
    pub exe: &'a Path,
    /// The user's login shell, from passwd.
    pub shell: &'a Path,
    /// The installing shell's PATH, put ahead of the login shell's by the supervisor: a login
    /// shell reads `~/.profile`, never `~/.bashrc`, where installers such as nvm's put theirs, and
    /// Debian's `/etc/profile` sets a fixed PATH, so a PATH in the unit's environment wouldn't
    /// survive it. Left out when a unit file can't hold it.
    pub path: Option<&'a str>,
    /// When the PATH was recorded, in unix seconds.
    pub path_at: i64,
    /// Install turned lingering on (`enabled_linger`).
    pub enabled_linger: bool,
}

/// The unit file for `start`, which runs taskman through the user's login shell, so it gets the
/// environment a login gives and, of the session that installed it, only the PATH. Fails for a
/// program path a unit file can't hold.
pub fn unit_text(start: &Start) -> Result<String, String> {
    let exe = start
        .exe
        .to_str()
        .filter(|e| e.starts_with('/') && !e.chars().any(char::is_control))
        .ok_or_else(|| format!("can't run taskman from {} as a service", start.exe.display()))?;
    let mut run = format!("exec {} service run", sh_quote(exe));
    let mut notes = String::new();
    if let Some(path) = start.path.filter(|p| usable_path(p)) {
        run.push_str(&format!(" --path {}", sh_quote(path)));
        notes.push_str(&format!("{PATH_NOTE}{}\n", crate::util::iso(start.path_at)));
    }
    if start.enabled_linger {
        notes.push_str(&format!("{LINGER_NOTE}\n"));
    }
    Ok(format!(
        "{HEADER}
{notes}[Unit]
Description=taskman in tmux (attach with: taskman attach)
# {START_BURST} starts in {START_MINUTES} minutes at most: a crash restarts it, a loop doesn't.
StartLimitIntervalSec={START_MINUTES}min
StartLimitBurst={START_BURST}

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
RestartSec={RESTART_SECS}
RestartPreventExitStatus={HELD}

[Install]
WantedBy=default.target
",
        shell = login_shell(start.shell),
        run = systemd_quote(&run),
    ))
}

/// Whether a PATH can go in the unit: one line of text, which any PATH a shell has should be.
fn usable_path(path: &str) -> bool {
    !path.is_empty() && !path.chars().any(char::is_control)
}

/// Whether the unit file `text` says install turned lingering on.
pub fn enabled_linger(text: &str) -> bool {
    text.lines().any(|l| l.trim_end() == LINGER_NOTE)
}

/// When the unit file `text` says install recorded its PATH, in unix seconds.
fn path_recorded(text: &str) -> Option<i64> {
    text.lines().find_map(|l| l.strip_prefix(PATH_NOTE)).and_then(crate::util::parse_ts)
}

/// Whether the unit file `text` carries a PATH from install.
fn carries_path(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("ExecStart=") && l.contains(" service run --path "))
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

/// Where install writes the unit: the user manager's own folder for the user's configuration,
/// `$XDG_CONFIG_HOME/systemd/user` as the manager sees it, which may not be as the installing
/// shell does. systemd.unit(5) puts its `.control` sibling first in the manager's `UnitPath`
/// (`unit_path`), outside the runtime folder (`runtime`, where the other `.control` is). Else
/// `fallback`.
pub fn unit_dir(unit_path: &str, runtime: Option<&Path>, fallback: &Path) -> PathBuf {
    unit_path
        .split_whitespace()
        .map(Path::new)
        .filter(|p| p.is_absolute() && !p.starts_with("/run"))
        .filter(|p| runtime.is_none_or(|r| !p.starts_with(r)))
        .find(|p| p.ends_with("systemd/user.control"))
        .map_or_else(|| fallback.to_path_buf(), |p| p.with_file_name("user"))
}

/// The properties `systemctl show` is asked for (`Shown`).
const SHOW: &str = "LoadState,ActiveState,SubState,Result,NRestarts,ExecMainStatus,\
    ActiveEnterTimestampMonotonic,FragmentPath";

/// What `systemctl --user show taskman.service -p SHOW` says, read as `key=value` lines in any
/// order. `--timestamp=unix` would need systemd 251; the monotonic time works on every version.
#[derive(Debug, Default, PartialEq)]
pub struct Shown {
    pub load: String,
    pub active: String,
    pub sub: String,
    pub result: String,
    pub restarts: u32,
    pub status: i32,
    /// When it last became active, in microseconds of CLOCK_MONOTONIC; 0 when it never has.
    pub since_us: u64,
    /// The unit file systemd loaded it from; empty when there's none.
    pub fragment: String,
}

pub fn parse_show(text: &str) -> Shown {
    let mut s = Shown::default();
    for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
        match key {
            "LoadState" => s.load = value.into(),
            "ActiveState" => s.active = value.into(),
            "SubState" => s.sub = value.into(),
            "Result" => s.result = value.into(),
            "NRestarts" => s.restarts = value.parse().unwrap_or(0),
            "ExecMainStatus" => s.status = value.parse().unwrap_or(0),
            "ActiveEnterTimestampMonotonic" => s.since_us = value.parse().unwrap_or(0),
            "FragmentPath" => s.fragment = value.into(),
            _ => {}
        }
    }
    s
}

impl Shown {
    fn running(&self) -> bool {
        matches!(self.active.as_str(), "active" | "reloading" | "refreshing")
    }
}

/// What `taskman service status` says of the unit, and its exit status, as `systemctl is-active`
/// gives them: 0 running, 3 not, 4 not installed. `now_us` is CLOCK_MONOTONIC's time. A `Shown`
/// with no `LoadState` is systemd not answering, which `show` makes an error before this.
pub fn report(s: &Shown, now_us: u64) -> (String, i32) {
    const AGAIN: &str = "taskman attach starts it again";
    const LOG: &str = "journalctl --user -u taskman says why";
    match s.load.as_str() {
        "loaded" => {}
        "not-found" => return ("not installed: taskman service install sets it up".into(), 4),
        load => {
            let what = if load.is_empty() { "unknown" } else { load };
            return (
                format!(
                    "systemd can't load the service ({what}): systemctl --user status taskman \
                     says why"
                ),
                3,
            );
        }
    }
    if s.running() {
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
        return (line, 0);
    }
    let line = match (s.active.as_str(), s.sub.as_str(), s.result.as_str()) {
        ("activating", "auto-restart" | "auto-restart-queued", _) => {
            format!("restarting after a crash, in {RESTART_SECS}s or less")
        }
        ("activating", ..) => "starting".into(),
        ("deactivating", ..) => "stopping".into(),
        (_, _, "start-limit-hit") => format!(
            "stopped: it was started {START_BURST} times in {START_MINUTES} minutes, so systemd \
             stopped starting it. {LOG}; {AGAIN}"
        ),
        (_, _, "exit-code") if s.status == HELD => "stopped: another taskman was running on the \
            same state. Quit that one, then: taskman attach"
            .into(),
        ("inactive", _, "success") => format!("stopped: taskman was quit; {AGAIN}"),
        (_, _, result) => format!("stopped: it failed ({result}). {LOG}; {AGAIN}"),
    };
    (line, 3)
}

// ---- the commands ---------------------------------------------------------------------------

pub fn run(args: &[String]) -> i32 {
    crate::cli::run("service", USAGE, args, |args| {
        let mut lex = Lexer::new(args, USAGE);
        let mut command = None;
        while let Some(arg) = lex.next()? {
            match arg {
                Arg::Word(w) if command.is_none() => command = Some(w),
                Arg::Word(w) => return Err(format!("unknown argument {w}\n\n{USAGE}")),
                Arg::Option(_) => return Err(lex.unknown()),
            }
        }
        match command {
            Some("install") => install(),
            Some("uninstall") => uninstall(),
            Some("status") => status(),
            Some(other) => Err(format!("unknown command service {other}\n\n{USAGE}")),
            None => Err(format!("say what to do\n\n{USAGE}")),
        }
    })
}

/// The user taskman runs as, from passwd rather than the environment, which `su` and `sudo` keep
/// from the user before.
struct User {
    name: String,
    shell: PathBuf,
}

impl User {
    fn me() -> Result<Self, String> {
        use std::ffi::CStr;
        // SAFETY: getuid reads no memory and can't fail.
        let uid = unsafe { libc::getuid() };
        let mut buf = vec![0u8; 16 * 1024];
        // SAFETY: a passwd of null pointers and zeros, which getpwuid_r fills in.
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is to memory of this frame, `buf` with its length; the strings it
        // leaves in `pw` point into `buf`, which outlives their reads below.
        let rc = unsafe {
            libc::getpwuid_r(uid, &raw mut pw, buf.as_mut_ptr().cast(), buf.len(), &raw mut found)
        };
        if rc != 0 || found.is_null() || pw.pw_name.is_null() {
            return Err(format!("couldn't look up user {uid} in the system's user list"));
        }
        let text = |p: *const libc::c_char| {
            // SAFETY: getpwuid_r succeeded, so a field that isn't null is a NUL-terminated string
            // in `buf`.
            (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
        };
        Ok(Self {
            name: text(pw.pw_name).unwrap_or_default(),
            shell: PathBuf::from(text(pw.pw_shell).unwrap_or_default()),
        })
    }
}

/// Fails unless this machine runs systemd. `TASKMAN_TEST_SYSTEMD` (yes or no) stands in for
/// systemd's own check in tests/service.rs, as test machines differ.
fn has_systemd() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("taskman service is for Linux with systemd; elsewhere, run taskman in tmux \
                    yourself"
            .into());
    }
    let booted = match std::env::var("TASKMAN_TEST_SYSTEMD").as_deref() {
        Ok("yes") => true,
        Ok("no") => false,
        // sd_booted(3)'s test.
        _ => Path::new("/run/systemd/system").is_dir(),
    };
    if booted {
        Ok(())
    } else {
        Err("taskman service needs systemd, and this machine doesn't run it".into())
    }
}

/// Runs `program` with `args`, returning its output, or its error output when it fails.
fn call(program: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let out = proc::run(Command::new(program).args(args), timeout).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{program} isn't installed"),
        _ => format!("{program} {}: {e}", args.join(" ")),
    })?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if err.is_empty() { format!("{program} {} failed", args.join(" ")) } else { err })
}

/// `systemctl --user` with `args`.
fn systemctl(args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut all = vec!["--user"];
    all.extend_from_slice(args);
    call("systemctl", &all, timeout)
}

/// The error for a user manager that doesn't answer, with what to do: under `su` or `sudo` there's
/// no user session, and no `XDG_RUNTIME_DIR` to find it with.
fn unreachable(user: &User, err: &str) -> String {
    let mut msg = format!("couldn't reach your user's systemd: {err}");
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        msg.push_str(&format!(
            "\nThis shell has no user session (no XDG_RUNTIME_DIR), as under su or sudo: log in \
             as {} directly, over ssh, and run it there",
            user.name
        ));
    }
    msg
}

/// What systemd says of the unit; an error when the user manager doesn't answer.
fn show(user: &User) -> Result<Shown, String> {
    let text = systemctl(&["show", UNIT, "-p", SHOW], CALL).map_err(|e| unreachable(user, &e))?;
    let shown = parse_show(&text);
    if shown.load.is_empty() {
        return Err(unreachable(user, "it said nothing of the taskman service"));
    }
    Ok(shown)
}

/// The folder install writes the unit in.
fn unit_folder(user: &User) -> Result<PathBuf, String> {
    let unit_path =
        systemctl(&["show", "-P", "UnitPath"], CALL).map_err(|e| unreachable(user, &e))?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::store::home().join(".config"));
    Ok(unit_dir(&unit_path, runtime.as_deref(), &config.join("systemd/user")))
}

/// Whether the user lingers, which starts their manager, and so the service, at boot; None when
/// loginctl doesn't say.
fn lingers(user: &User) -> Option<bool> {
    let out = call("loginctl", &["show-user", &user.name, "-p", "Linger", "--value"], CALL).ok()?;
    match out.trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// What came of turning lingering on.
#[derive(Debug, PartialEq)]
enum Linger {
    /// It's on, and install didn't turn it on (or can't tell it did).
    On,
    /// Install turned it on.
    Turned,
    /// It's off, and turning it on was refused: without polkit, only root may.
    Refused(String),
}

/// Turns lingering on. Only when loginctl said it was off does install count it as turned on, so
/// uninstall never turns off lingering that someone else turned on.
fn enable_linger(user: &User) -> Linger {
    let was = lingers(user);
    if was == Some(true) {
        return Linger::On;
    }
    match call("loginctl", &["enable-linger", "--no-ask-password", &user.name], CALL) {
        Ok(_) if was == Some(false) => Linger::Turned,
        Ok(_) => Linger::On,
        Err(e) => Linger::Refused(e),
    }
}

/// The time on CLOCK_MONOTONIC in microseconds, the clock of systemd's monotonic timestamps.
fn monotonic_us() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes the timespec of this frame.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) };
    let secs = u64::try_from(ts.tv_sec).unwrap_or(0);
    let micros = u64::try_from(ts.tv_nsec).unwrap_or(0) / 1000;
    secs.saturating_mul(1_000_000).saturating_add(micros)
}

/// Fails for root: `sudo taskman service install` would set up root's service, and `--user` finds
/// no user manager under sudo anyway.
fn not_root() -> Result<(), String> {
    // SAFETY: getuid reads no memory and can't fail.
    if unsafe { libc::getuid() } == 0 {
        return Err("run it as yourself, without sudo: it sets up your own user's service".into());
    }
    Ok(())
}

/// The first line of every unit taskman writes, by which install and uninstall know their own.
const HEADER: &str = "# Made by taskman service install; taskman service uninstall removes it.";

/// The unit file at `file` when taskman wrote it, None when there's none, and an error when what's
/// there isn't taskman's (the user's own, or a link such as a mask): install and uninstall leave
/// those alone, before changing anything.
fn own_unit(file: &Path) -> Result<Option<String>, String> {
    let not_ours = || {
        format!(
            "{} isn't a unit taskman made: rename or remove it, then run this again",
            crate::store::tilde(file)
        )
    };
    match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("couldn't read {}: {e}", crate::store::tilde(file))),
        Ok(m) if !m.file_type().is_file() => return Err(not_ours()),
        Ok(_) => {}
    }
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("couldn't read {}: {e}", crate::store::tilde(file)))?;
    if text.lines().next() == Some(HEADER) { Ok(Some(text)) } else { Err(not_ours()) }
}

/// Fails when systemd would run a `taskman.service` other than taskman's at `file`: a mask, or
/// one in another of its folders (an administrator's in /etc, a package's).
fn no_other_unit(shown: &Shown, file: &Path) -> Result<(), String> {
    if shown.load == "masked" {
        return Err("taskman.service is masked: unmask it (systemctl --user unmask \
                    taskman.service), then run this again"
            .into());
    }
    let fragment = Path::new(&shown.fragment);
    if shown.fragment.is_empty() || fragment == file {
        return Ok(());
    }
    Err(format!(
        "systemd runs a taskman.service from {} that taskman didn't make: remove it, then run \
         this again",
        crate::store::tilde(fragment)
    ))
}

/// The installing shell's `path`, as the unit carries it: the folders in it that exist
/// (`is_dir`), each once. `.`, empty and relative entries would be the folder of each session
/// in the service, a worktree. None when no folder is left.
pub fn kept_path(path: &str, is_dir: impl Fn(&Path) -> bool) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    let kept: Vec<&str> = path
        .split(':')
        .filter(|d| d.starts_with('/') && !d.chars().any(char::is_control))
        .filter(|d| is_dir(Path::new(d)) && seen.insert(*d))
        .collect();
    (!kept.is_empty()).then(|| kept.join(":"))
}

fn install() -> Result<i32, String> {
    not_root()?;
    has_systemd()?;
    let user = User::me()?;
    let file = unit_folder(&user)?.join(UNIT);
    let before = own_unit(&file)?;
    no_other_unit(&show(&user)?, &file)?;
    call("tmux", &["-V"], CALL).map_err(|e| {
        format!("taskman service runs taskman in tmux: install it with your package manager ({e})")
    })?;
    let exe =
        std::env::current_exe().map_err(|e| format!("couldn't tell where taskman is: {e}"))?;
    let path = std::env::var("PATH").ok().and_then(|p| kept_path(&p, Path::is_dir));
    let write = |enabled_linger| -> Result<String, String> {
        let text = unit_text(&Start {
            exe: &exe,
            shell: &user.shell,
            path: path.as_deref(),
            path_at: crate::util::now(),
            enabled_linger,
        })?;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("couldn't make {}: {e}", crate::store::tilde(dir)))?;
        }
        crate::store::write_atomic(&file, text.as_bytes())
            .map_err(|e| format!("couldn't write {}: {e}", crate::store::tilde(&file)))?;
        systemctl(&["daemon-reload"], CALL)?;
        Ok(text)
    };
    // A reinstall keeps what the first install did; the note is new only once lingering is on.
    let noted = before.as_deref().is_some_and(enabled_linger);
    let text = write(noted)?;
    systemctl(&["enable", UNIT], CALL)?;
    if show(&user)?.running() {
        out!("Installed again. taskman runs in the service already; the change applies when it");
        out!("next starts: quit it ({} q in it), then taskman attach starts it.", keys::prefix());
    } else {
        // A unit given up on (the start limit) starts again only once reset.
        let _ = systemctl(&["reset-failed", UNIT], CALL);
        systemctl(&["start", UNIT], CALL)?;
        out!("Installed: taskman runs in the background, in tmux.");
    }
    out!("Attach with: taskman attach (and detach with tmux's prefix, then d)");
    if !carries_path(&text) {
        out!("This shell's PATH can't go in the service: its sessions get a login's PATH.");
    }
    // Last, so nothing after turning it on can fail and leave it on with no note to turn it off.
    let linger = enable_linger(&user);
    if linger == Linger::Turned
        && !noted
        && let Err(e) = write(true)
    {
        let _ = call("loginctl", &["disable-linger", "--no-ask-password", &user.name], CALL);
        return Err(e);
    }
    match linger {
        Linger::On | Linger::Turned => {
            out!("It starts when this machine boots, with nobody logged in.");
        }
        Linger::Refused(e) => {
            out!("It won't start when this machine boots until you run ({e}):");
            out!("  sudo loginctl enable-linger {}", user.name);
        }
    }
    Ok(0)
}

fn uninstall() -> Result<i32, String> {
    not_root()?;
    has_systemd()?;
    let user = User::me()?;
    let file = unit_folder(&user)?.join(UNIT);
    let shown = show(&user)?;
    // Before anything changes: only taskman's own unit, in its own folder, is stopped and removed.
    let own = own_unit(&file)?;
    no_other_unit(&shown, &file)?;
    let Some(text) = own else {
        out!("The taskman service isn't installed.");
        return Ok(0);
    };
    if shown.running() {
        out!("Stopping taskman: it saves and quits as on {} q.", keys::prefix());
    }
    systemctl(&["disable", "--now", UNIT], STOP)?;
    std::fs::remove_file(&file)
        .map_err(|e| format!("couldn't remove {}: {e}", crate::store::tilde(&file)))?;
    systemctl(&["daemon-reload"], CALL)?;
    let _ = systemctl(&["reset-failed", UNIT], CALL);
    out!("Removed the taskman service.");
    if enabled_linger(&text) {
        let off = call("loginctl", &["disable-linger", "--no-ask-password", &user.name], CALL);
        if let Err(e) = off {
            out!("Lingering, which install turned on, stays on until you run ({e}):");
            out!("  sudo loginctl disable-linger {}", user.name);
        }
    }
    Ok(0)
}

fn status() -> Result<i32, String> {
    not_root()?;
    has_systemd()?;
    let user = User::me()?;
    let shown = show(&user)?;
    let (line, code) = report(&shown, monotonic_us());
    out!("{line}");
    if shown.load != "loaded" {
        return Ok(code);
    }
    match lingers(&user) {
        Some(true) => out!("Starts at boot: yes"),
        Some(false) => {
            out!("Starts at boot: no, until you run: sudo loginctl enable-linger {}", user.name);
        }
        None => {}
    }
    if let Ok(text) = std::fs::read_to_string(&shown.fragment)
        && carries_path(&text)
    {
        let when = path_recorded(&text)
            .map(|at| format!(", {}", crate::util::ago_words(crate::util::now() - at)))
            .unwrap_or_default();
        out!("PATH: recorded when you installed{when}; run install again after changing it");
    }
    Ok(code)
}

// ---- the supervisor ---------------------------------------------------------------------------

/// `recorded` (install's PATH) and then what `login` (the login shell's) adds to it, each folder
/// once, relative and empty entries (the current folder) left out.
pub fn merged_path(recorded: &str, login: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    recorded
        .split(':')
        .chain(login.split(':'))
        .filter(|d| d.starts_with('/') && seen.insert(*d))
        .collect::<Vec<_>>()
        .join(":")
}

/// What `/proc/PID/stat` (`text`) says of a process: its state letter and start time, by which a
/// process whose pid is used again later isn't taken for it (proc_pid_stat(5): fields 3 and 22,
/// after the command in parentheses, which may hold anything).
pub fn stat_fields(text: &str) -> Option<(char, &str)> {
    let rest = &text[text.rfind(')')? + 1..];
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    Some((state, fields.nth(18)?))
}

/// A process the supervisor waits on, which isn't its child: tmux's.
struct Watched {
    pid: i32,
    start: Option<String>,
}

impl Watched {
    fn stat(pid: i32) -> Option<(char, String)> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat_fields(&text).map(|(state, start)| (state, start.to_string()))
    }

    fn new(pid: i32) -> Self {
        Self { pid, start: Self::stat(pid).map(|(_, start)| start) }
    }

    /// Whether it has ended: gone, a zombie tmux hasn't reaped yet, or another process now.
    fn ended(&self) -> bool {
        match Self::stat(self.pid) {
            None => true,
            Some((state, start)) => matches!(state, 'Z' | 'X') || Some(start) != self.start,
        }
    }
}

/// How taskman ended, from what it left, for the supervisor's exit status: another taskman holding
/// the state folder (`held`) is `HELD`; its heartbeat gone is a quit, 0; left behind, it crashed
/// or was killed, 1. Not tmux's `pane_dead_status`: tmux 3.4 can miss the end of a pane's process
/// under load (seen in 2 of 36 servers at once), leaving it unreaped with no status.
pub fn ending(held: bool, heartbeat_left: bool) -> i32 {
    match (held, heartbeat_left) {
        (true, _) => HELD,
        (false, false) => 0,
        (false, true) => 1,
    }
}

/// What the supervisor hears.
enum Heard {
    /// A signal asking it to stop: systemd stopping the unit, or the machine shutting down.
    Stop,
    /// taskman ended.
    Ended,
}

/// `tmux -L SOCKET` with `args`.
fn tmux(args: &[&str]) -> Command {
    let mut cmd = Command::new("tmux");
    cmd.args(["-L", SOCKET]).args(args);
    cmd
}

/// Runs `tmux` with `args`, its output when it succeeds.
fn tmux_out(args: &[&str]) -> Option<String> {
    let out = proc::run(&mut tmux(args), CALL).ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// How often the supervisor looks whether taskman has ended.
const WATCH: Duration = Duration::from_millis(500);

/// `taskman service run`, which the unit runs: starts taskman in a tmux session on a server of its
/// own, waits for it and ends as it did, so systemd sees a crash (and restarts it) and a quit (and
/// doesn't). A stop signal has taskman quit as on `prefix q`, saving first, and waits for it,
/// before the server goes; systemd kills what's left (KillMode=mixed) only once this ends. What it
/// says goes to the journal (`journalctl --user -u taskman`).
pub fn supervise(args: &[String]) -> i32 {
    match supervise_with(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("taskman service: {}", crate::untrusted::clean(&e));
            1
        }
    }
}

fn supervise_with(args: &[String]) -> Result<i32, String> {
    let mut recorded = None;
    let mut lex = Lexer::new(args, USAGE);
    while let Some(arg) = lex.next()? {
        match arg {
            Arg::Option("--path") => recorded = Some(lex.value()?.to_string()),
            Arg::Option(_) => return Err(lex.unknown()),
            Arg::Word(w) => return Err(format!("unknown argument {w}")),
        }
    }
    // Before anything else, so a stop that comes while it starts isn't lost.
    let (tx, rx) = std::sync::mpsc::channel();
    let signals = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
    let mut caught = signal_hook::iterator::Signals::new(signals)
        .map_err(|e| format!("couldn't catch signals: {e}"))?;
    let stops = tx.clone();
    std::thread::spawn(move || {
        for _ in caught.forever() {
            let _ = stops.send(Heard::Stop);
        }
    });

    let exe =
        std::env::current_exe().map_err(|e| format!("couldn't tell where taskman is: {e}"))?;
    let exe = exe.to_str().ok_or("taskman's path isn't text")?.to_string();
    let login = std::env::var("PATH").unwrap_or_default();
    let path = merged_path(recorded.as_deref().unwrap_or(""), &login);

    // A server left by a supervisor that was killed: its taskman would hold the state folder.
    if tmux_out(&["has-session", "-t", SESSION]).is_some() {
        eprintln!("taskman service: stopping the tmux server a stopped service left running");
        let _ = tmux_out(&["kill-server"]);
        let until = std::time::Instant::now() + Duration::from_secs(40);
        while crate::store::locked() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    let mut start = tmux(&[
        "new-session",
        "-d",
        "-s",
        SESSION,
        "-x",
        "200",
        "-y",
        "50",
        "-P",
        "-F",
        "#{pane_pid}",
        "--",
        &exe,
        PANE_FLAG,
        ";",
        // In the same command sequence as the session, so it applies before taskman can end: the
        // pane stays, for what it showed as it ended to go to the journal.
        "set-option",
        "-w",
        "-t",
        SESSION,
        "remain-on-exit",
        "on",
    ]);
    // The server's environment is every pane's.
    for var in SYSTEMD_ENV {
        start.env_remove(var);
    }
    start.env("PATH", &path);
    let out = proc::run(&mut start, CALL).map_err(|e| format!("couldn't run tmux: {e}"))?;
    let Ok(pid) = String::from_utf8_lossy(&out.stdout).trim().parse::<i32>() else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("tmux didn't start taskman: {err}"));
    };
    let taskman = Watched::new(pid);
    let ended = tx;
    std::thread::spawn(move || {
        while !taskman.ended() {
            std::thread::sleep(WATCH);
        }
        let _ = ended.send(Heard::Ended);
    });

    let mut stopping = false;
    while let Ok(heard) = rx.recv() {
        match heard {
            Heard::Stop => {
                // A second signal is a second SIGTERM for taskman, which then stops waiting for
                // git.
                stopping = true;
                // SAFETY: kill sends a signal and touches no memory.
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
            Heard::Ended => break,
        }
    }
    // The lock file names who took the lock. A lock still held in this taskman's name is a process
    // it forked a moment before it was killed, which holds it until it runs its program.
    let holder = std::fs::read_to_string(crate::store::state_dir().join("lock"))
        .ok()
        .and_then(|p| p.trim().parse::<i32>().ok());
    let held = crate::store::locked() && holder != Some(pid);
    let status = ending(held, crate::add::left_behind());
    if status == HELD {
        let who = holder.map(|p| format!(" (pid {p})")).unwrap_or_default();
        eprintln!(
            "taskman service: {}",
            crate::store::already_running(&crate::store::state_dir(), &who)
        );
    } else if status != 0 && !stopping {
        // What taskman said as it ended, which only the pane shows, if tmux kept it.
        if let Some(screen) = tmux_out(&["capture-pane", "-p", "-J", "-t", SESSION]) {
            for line in screen.lines().filter(|l| !l.trim().is_empty()) {
                eprintln!("{}", crate::untrusted::line(line));
            }
        }
        eprintln!("taskman service: taskman ended without quitting: it crashed or was killed");
    }
    let _ = tmux_out(&["kill-server"]);
    Ok(if stopping { 0 } else { status })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn start<'a>(exe: &'a str, path: Option<&'a str>, linger: bool) -> Start<'a> {
        Start {
            exe: Path::new(exe),
            shell: Path::new("/bin/bash"),
            path,
            path_at: 1_796_637_711,
            enabled_linger: linger,
        }
    }

    #[test]
    fn unit_file() {
        let text = unit_text(&start("/home/tester/.local/bin/taskman", None, false)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines,
            [
                "# Made by taskman service install; taskman service uninstall removes it.",
                "[Unit]",
                "Description=taskman in tmux (attach with: taskman attach)",
                "# 5 starts in 10 minutes at most: a crash restarts it, a loop doesn't.",
                "StartLimitIntervalSec=10min",
                "StartLimitBurst=5",
                "",
                "[Service]",
                "# The supervisor: it starts taskman in tmux, waits for it and ends with its exit \
                 status.",
                "Type=exec",
                r#"ExecStart=/bin/bash -l -c "exec /home/tester/.local/bin/taskman service run""#,
                "WorkingDirectory=%h",
                "# What the session that installed it may have left in the user manager.",
                "UnsetEnvironment=SSH_AUTH_SOCK SSH_CONNECTION SSH_CLIENT SSH_TTY",
                "UnsetEnvironment=DISPLAY WAYLAND_DISPLAY TMUX TMUX_PANE",
                "# A stop signals the supervisor alone, which has taskman quit and save first.",
                "KillMode=mixed",
                "TimeoutStopSec=45",
                "# One session's CLI killed for memory doesn't stop the rest.",
                "OOMPolicy=continue",
                "Restart=on-failure",
                "RestartSec=10",
                "RestartPreventExitStatus=75",
                "",
                "[Install]",
                "WantedBy=default.target",
            ]
        );
        assert!(!enabled_linger(&text) && !carries_path(&text));
        let noted = unit_text(&start("/opt/taskman", None, true)).unwrap();
        assert!(enabled_linger(&noted));
        // The note is a comment, ahead of the first section.
        assert!(noted.find(LINGER_NOTE).unwrap() < noted.find("[Unit]").unwrap());
    }

    #[test]
    fn carries_the_installing_path() {
        let path = "/home/tester/.nvm/versions/node/v22/bin:/usr/bin:/bin";
        let text = unit_text(&start("/opt/taskman", Some(path), false)).unwrap();
        assert!(text.contains(&format!(
            "ExecStart=/bin/bash -l -c \"exec /opt/taskman service run --path {path}\"\n"
        )));
        assert!(carries_path(&text));
        assert!(text.starts_with(&format!("{HEADER}\n# PATH recorded at install: 2026-12-0")));
        assert_eq!(path_recorded(&text), Some(1_796_637_711));
        // One a unit can't hold is left out, not mangled.
        for odd in ["", "/bin\n/usr/bin"] {
            let text = unit_text(&start("/opt/taskman", Some(odd), false)).unwrap();
            assert!(!carries_path(&text), "{odd:?}");
        }
    }

    #[test]
    fn refuses_paths_a_unit_cannot_hold() {
        assert!(unit_text(&start("taskman", None, false)).is_err());
        assert!(unit_text(&start("/opt/a\nb/taskman", None, false)).is_err());
        use std::os::unix::ffi::OsStrExt;
        let not_utf8 = std::ffi::OsStr::from_bytes(b"/opt/\xff/taskman");
        let s = Start { exe: Path::new(not_utf8), ..start("/", None, false) };
        assert!(unit_text(&s).is_err());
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
    fn unit_folder_from_unit_path() {
        let run = Some(Path::new("/run/user/1000"));
        let fallback = Path::new("/home/tester/.config/systemd/user");
        let path = "/home/tester/.config/systemd/user.control /run/user/1000/systemd/user.control \
            /run/user/1000/systemd/transient /home/tester/.config/systemd/user /etc/systemd/user \
            /home/tester/.local/share/systemd/user /usr/lib/systemd/user";
        assert_eq!(unit_dir(path, run, fallback), Path::new("/home/tester/.config/systemd/user"));
        // The manager's own XDG_CONFIG_HOME, not the shell's, wherever it is.
        let moved = "/run/user/1000/systemd/user.control /srv/conf/systemd/user.control \
            /srv/conf/systemd/user /etc/systemd/user";
        assert_eq!(unit_dir(moved, run, fallback), Path::new("/srv/conf/systemd/user"));
        // A runtime folder elsewhere than /run.
        let elsewhere = "/tmp/rt/systemd/user.control /home/t/c/systemd/user.control";
        assert_eq!(
            unit_dir(elsewhere, Some(Path::new("/tmp/rt")), fallback),
            Path::new("/home/t/c/systemd/user")
        );
        // None named, or only the runtime one, or a relative one.
        assert_eq!(unit_dir("", run, fallback), fallback);
        assert_eq!(unit_dir("/run/user/1000/systemd/user.control", None, fallback), fallback);
        assert_eq!(unit_dir("conf/systemd/user.control", run, fallback), fallback);
    }

    const MINUTE: u64 = 60_000_000;

    #[test]
    fn reads_show_in_any_order() {
        let a = parse_show(
            "Result=success\nNRestarts=2\nExecMainStatus=0\nLoadState=loaded\nActiveState=active\n\
             SubState=running\nActiveEnterTimestampMonotonic=1000\nFragmentPath=/a=b/x.service\n",
        );
        let b = parse_show(
            "FragmentPath=/a=b/x.service\nActiveEnterTimestampMonotonic=1000\n\
             ActiveState=active\nLoadState=loaded\nNRestarts=2\nResult=success\nSubState=running\n\
             ExecMainStatus=0\n",
        );
        assert_eq!(a, b);
        assert_eq!((a.restarts, a.since_us, a.active.as_str()), (2, 1000, "active"));
        // An `=` in a value stays in it.
        assert_eq!(a.fragment, "/a=b/x.service");
        // Garbage and an older systemd without a property read as the defaults.
        assert_eq!(parse_show("NRestarts=\nnonsense\n=\n"), Shown::default());
    }

    #[test]
    fn status_lines() {
        let now = 1000 * MINUTE;
        let report_of = |text: &str| report(&parse_show(text), now);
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
        assert_eq!(report_of("LoadState=loaded\nActiveState=refreshing\n"), ("running".into(), 0));
        assert_eq!(report_of("LoadState=loaded\nActiveState=activating\n"), ("starting".into(), 3));
        for sub in ["auto-restart", "auto-restart-queued"] {
            let text = format!("LoadState=loaded\nActiveState=activating\nSubState={sub}\n");
            assert_eq!(report_of(&text).0, "restarting after a crash, in 10s or less");
        }
        assert_eq!(
            report_of("LoadState=loaded\nActiveState=inactive\nResult=success\n"),
            ("stopped: taskman was quit; taskman attach starts it again".into(), 3)
        );
        assert_eq!(
            report_of("LoadState=loaded\nActiveState=failed\nResult=start-limit-hit\n").0,
            "stopped: it was started 5 times in 10 minutes, so systemd stopped starting it. \
             journalctl --user -u taskman says why; taskman attach starts it again"
        );
        assert_eq!(
            report_of(
                "LoadState=loaded\nActiveState=failed\nResult=exit-code\nExecMainStatus=75\n"
            )
            .0,
            "stopped: another taskman was running on the same state. Quit that one, then: \
             taskman attach"
        );
        assert_eq!(
            report_of("LoadState=loaded\nActiveState=failed\nResult=signal\nExecMainStatus=9\n").0,
            "stopped: it failed (signal). journalctl --user -u taskman says why; \
             taskman attach starts it again"
        );
        // Never "quit" when systemd can't load it, or said nothing.
        for text in ["LoadState=masked\nActiveState=inactive\nResult=success\n", ""] {
            let (line, code) = report_of(text);
            assert!(line.starts_with("systemd can't load the service ("), "{line}");
            assert_eq!(code, 3);
        }
    }

    #[test]
    fn path_merge() {
        assert_eq!(
            merged_path("/home/t/.nvm/bin:/usr/bin:/bin", "/usr/local/bin:/usr/bin:/bin"),
            "/home/t/.nvm/bin:/usr/bin:/bin:/usr/local/bin"
        );
        assert_eq!(merged_path("", "/usr/bin"), "/usr/bin");
        assert_eq!(merged_path("/a::/b:.:rel", ":/a:x"), "/a:/b");
    }

    #[test]
    fn keeps_the_path_folders() {
        let dirs = ["/usr/bin", "/bin", "/home/t/.nvm/bin"];
        let is_dir = |p: &Path| dirs.iter().any(|d| Path::new(d) == p);
        assert_eq!(
            kept_path(".:/usr/bin::rel/bin:/gone:/bin:/usr/bin:/home/t/.nvm/bin", is_dir)
                .as_deref(),
            Some("/usr/bin:/bin:/home/t/.nvm/bin")
        );
        assert_eq!(kept_path(".:rel:", is_dir), None);
        assert_eq!(kept_path("", is_dir), None);
    }

    #[test]
    fn process_stat() {
        let stat = "4242 (task man) 7) S 1 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 3 0 \
                    98765 1000 10 18446744073709551615";
        assert_eq!(stat_fields(stat), Some(('S', "98765")));
        assert_eq!(stat_fields("4242 (x) Z 1 2 3"), None);
        assert_eq!(stat_fields("garbage"), None);
    }

    #[test]
    fn how_it_ended() {
        assert_eq!(ending(true, true), HELD);
        assert_eq!(ending(true, false), HELD);
        assert_eq!(ending(false, false), 0);
        assert_eq!(ending(false, true), 1);
    }

    /// systemd's reading of one double-quoted word of a command line, from systemd.syntax(7) and
    /// systemd.service(5): the specifiers (`%%`), then the quotes and C escapes, then `$$` when the
    /// command runs. A model of what `systemd_quote` writes only, which the review of this code
    /// checked against systemd 255 itself (`systemd --test`); the VM check script runs the unit.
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

    /// What sh makes of `words`, one line per word, by asking it.
    fn sh_words(words: &str) -> Vec<String> {
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s\\n' {words}")])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().lines().map(String::from).collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Any program path and PATH, quotes, `%`, `$`, backslashes and spaces included, reach sh
        /// as words that are themselves again.
        #[test]
        fn exec_start_round_trips(
            name in "[ -~\u{e9}\u{4e2d}]{1,24}",
            path in "[ -~\u{e9}]{1,24}",
        ) {
            let exe = format!("/opt/{name}/taskman");
            let text = unit_text(&start(&exe, Some(&path), false)).unwrap();
            let line = text.lines().find(|l| l.starts_with("ExecStart=")).unwrap();
            let word = line.strip_prefix("ExecStart=/bin/bash -l -c ").unwrap();
            let command = systemd_unquote(word);
            let words = command.strip_prefix("exec ").unwrap();
            prop_assert_eq!(
                sh_words(words),
                [exe, "service".into(), "run".into(), "--path".into(), path]
            );
        }

        /// Any lines, in any order, read the same, and never panic.
        #[test]
        fn show_reads_any_order(
            lines in proptest::collection::vec("[A-Za-z]{0,12}=[ -~]{0,16}|[ -~]{0,20}", 0..12),
            seed in any::<u64>(),
        ) {
            // The last of a key repeated wins: keep each key once, so order can't matter.
            let mut seen = std::collections::HashSet::new();
            let lines: Vec<String> = lines
                .into_iter()
                .filter(|l| seen.insert(l.split_once('=').map_or(l.clone(), |(k, _)| k.into())))
                .collect();
            let mut shuffled = lines.clone();
            let n = shuffled.len();
            for i in 0..n {
                let j = usize::try_from(seed.rotate_left(u32::try_from(i).unwrap())).unwrap() % n;
                shuffled.swap(i, j);
            }
            prop_assert_eq!(parse_show(&lines.join("\n")), parse_show(&shuffled.join("\n")));
        }
    }
}
