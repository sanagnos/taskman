//! `taskman service`: taskman as a systemd user service on a headless Linux machine, in a tmux
//! session on a socket of its own, for the user to attach to over ssh (`taskman attach`). This file
//! holds the unit file, what `systemctl show` says about it, and the commands built on them.

use crate::cli::{Arg, Lexer, out};
use crate::{keys, proc};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const USAGE: &str = "Usage: taskman service install|uninstall|status

Runs taskman in the background on a Linux machine with systemd, in a tmux session that starts when
the machine boots, with nobody logged in, once lingering is on (install turns it on where it can).
Attach to it over ssh with: taskman attach

  install    set it up and start it. Its sessions get this shell's PATH; run install again
             after changing it
  uninstall  stop it, as quitting taskman would, and remove it
  status     whether it runs, and since when";

const ATTACH_USAGE: &str = "Usage: taskman attach

Attaches this terminal to taskman running in the background (taskman service install), starting
it first if it's stopped. Detach with tmux's prefix, then d: taskman runs on.

The same by hand, once it runs: tmux -N -L taskman attach -t taskman";

/// A variable the tests set (`TASKMAN_TEST_…`), read in debug builds only: a release never acts on
/// one.
fn test_var(name: &str) -> Option<std::ffi::OsString> {
    if cfg!(debug_assertions) { std::env::var_os(name) } else { None }
}

/// How long `taskman attach` waits for the service's tmux session: a supervisor waits up to 40s
/// for a taskman a killed one left to finish quitting. `TASKMAN_TEST_ATTACH_WAIT_MS` shortens it
/// for tests/service.rs.
fn attach_wait() -> Duration {
    let ms = test_var("TASKMAN_TEST_ATTACH_WAIT_MS").and_then(|v| v.to_str()?.parse().ok());
    ms.map_or(Duration::from_secs(60), Duration::from_millis)
}

/// The oldest tmux the service works with: 3.2 added `-N`, which keeps `taskman attach` from
/// starting a tmux server in the login it runs in, when the service's ends just before it attaches.
const TMUX_MIN: (u32, u32) = (3, 2);

/// The version `tmux -V` prints ("tmux 3.4", "tmux 3.2a", "tmux next-3.6"), as major and minor;
/// None for one without a number ("tmux master", a build from its repository).
pub fn tmux_version(text: &str) -> Option<(u32, u32)> {
    let version = text.trim().strip_prefix("tmux ")?;
    let version = version.strip_prefix("next-").unwrap_or(version);
    let (major, rest) = version.split_once('.')?;
    let minor: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Fails unless tmux is installed and new enough (`TMUX_MIN`); a version it can't read passes.
fn tmux_ok() -> Result<(), String> {
    let (major, minor) = TMUX_MIN;
    let text = call("tmux", &["-V"], CALL).map_err(|e| {
        format!(
            "taskman service runs taskman in tmux {major}.{minor} or newer: install it with your \
             package manager ({e})"
        )
    })?;
    match tmux_version(&text) {
        Some(found) if found < TMUX_MIN => Err(format!(
            "taskman service needs tmux {major}.{minor} or newer, and this is {}: install a newer \
             one",
            text.trim()
        )),
        _ => Ok(()),
    }
}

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

/// What systemd tells the process it starts about the service (systemd.exec(5), "Environment
/// Variables Set or Propagated by the Service Manager"), which would reach every pane of the tmux
/// server and every CLI in them: tmux clears only `LISTEN_*`, a program seeing `JOURNAL_STREAM` may
/// log as if to the journal, and one using `MEMORY_PRESSURE_WATCH` would watch the service's memory
/// rather than its own. Not those every login has too (`PATH`, `HOME`, `XDG_RUNTIME_DIR`).
const SYSTEMD_ENV: &[&str] = &[
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "MANAGERPID",
    "MAINPID",
    "SYSTEMD_EXEC_PID",
    "NOTIFY_SOCKET",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "MEMORY_PRESSURE_WATCH",
    "MEMORY_PRESSURE_WRITE",
    "FDSTORE",
    "RUNTIME_DIRECTORY",
    "STATE_DIRECTORY",
    "CACHE_DIRECTORY",
    "LOGS_DIRECTORY",
    "CONFIGURATION_DIRECTORY",
    "CREDENTIALS_DIRECTORY",
    "LOG_NAMESPACE",
    "TRIGGER_UNIT",
    "TRIGGER_PATH",
    "TRIGGER_TIMER_REALTIME_USEC",
    "TRIGGER_TIMER_MONOTONIC_USEC",
];

/// The user bus's address for the tmux server, one nothing listens on. tmux built with systemd
/// support (Ubuntu's, for one) asks the user manager, over the bus, to move each new pane into a
/// scope of its own (`tmux-spawn-*.scope`), out of taskman.service: the unit's OOMPolicy and
/// KillMode would then not reach taskman and its CLIs, and systemd stopping that scope when one CLI
/// is killed for memory (`OOMPolicy=stop`, the default for scopes) would stop taskman too. The
/// call is made by the server, with its own environment, so a server that can't reach the bus
/// leaves the pane where it is; the pane gets the real address back (`set-environment`).
const NO_BUS: &str = "unix:path=/dev/null";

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
    ActiveEnterTimestampMonotonic,FragmentPath,StartLimitBurst,StartLimitIntervalUSec";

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
    /// How many starts systemd allows in `limit_interval`, as the unit (or a drop-in) sets it;
    /// None when not said, and 0 for no limit.
    pub limit_burst: Option<u32>,
    /// That interval as systemd writes it (`10min`); empty when not said.
    pub limit_interval: String,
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
            "StartLimitBurst" => s.limit_burst = value.parse().ok(),
            "StartLimitIntervalUSec" => s.limit_interval = value.into(),
            _ => {}
        }
    }
    s
}

impl Shown {
    fn running(&self) -> bool {
        matches!(self.active.as_str(), "active" | "reloading" | "refreshing")
    }

    /// Whether systemd gave up starting it. An auto-restart the limit refuses leaves the unit
    /// failed with the crash's own result (exit-code, say), as systemd keeps a unit's first
    /// failure, and as many restarts as starts are allowed (the first start counts).
    /// `start-limit-hit` is what a start by hand the limit refuses says, when the unit wasn't
    /// failed. With no limit (a drop-in's 0 for either), only that.
    fn gave_up(&self) -> bool {
        let burst = self.limit_burst.unwrap_or(START_BURST);
        let limited = burst > 0 && self.limit_interval != "0";
        self.active == "failed"
            && (self.result == "start-limit-hit" || (limited && self.restarts >= burst))
    }

    /// The start limit in words: "5 times in 10 minutes".
    fn limit_words(&self) -> String {
        let Some(burst) = self.limit_burst else {
            return format!("{START_BURST} times in {START_MINUTES} minutes");
        };
        match span_words(&self.limit_interval) {
            Some(span) => format!("{burst} times in {span}"),
            None => format!("{burst} times too quickly"),
        }
    }
}

/// A time span as `systemctl show` writes one (`10min`, `1min 30s`, `2h`) in words: "10 minutes",
/// "90 seconds", "2 hours". None for one it doesn't write so (`infinity`, sub-second parts).
fn span_words(span: &str) -> Option<String> {
    let mut secs: u64 = 0;
    for part in span.split_whitespace() {
        let digits = part.find(|c: char| !c.is_ascii_digit())?;
        let (n, unit) = part.split_at(digits);
        let n: u64 = n.parse().ok()?;
        let each = match unit {
            "s" => 1,
            "min" => 60,
            "h" => 3600,
            "d" => 86_400,
            _ => return None,
        };
        secs = secs.checked_add(n.checked_mul(each)?)?;
    }
    let (n, unit) = match secs {
        0 => return None,
        s if s % 3600 == 0 => (s / 3600, "hour"),
        s if s % 60 == 0 => (s / 60, "minute"),
        s => (s, "second"),
    };
    Some(format!("{n} {unit}{}", if n == 1 { "" } else { "s" }))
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
        (_, _, "exit-code") if s.status == HELD => "stopped: another taskman was running on the \
            same state. Quit that one, then: taskman attach"
            .into(),
        _ if s.gave_up() => format!(
            "stopped: it was started {}, so systemd stopped starting it. {LOG}; {AGAIN}",
            s.limit_words()
        ),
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
    /// The home folder in passwd, which `sudo -u` doesn't change as it may `HOME`;
    /// `TASKMAN_TEST_PASSWD_HOME` in tests, so they never look in the developer's own.
    home: PathBuf,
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
            home: test_var("TASKMAN_TEST_PASSWD_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(text(pw.pw_dir).unwrap_or_default())),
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
    let booted = match test_var("TASKMAN_TEST_SYSTEMD").as_ref().and_then(|v| v.to_str()) {
        Some("yes") => true,
        Some("no") => false,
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
/// `does` says what the command does with the user's service: "sets up", "attaches to".
fn not_root(does: &str) -> Result<(), String> {
    // SAFETY: getuid reads no memory and can't fail.
    if unsafe { libc::getuid() } == 0 {
        return Err(format!("run it as yourself, without sudo: it {does} your own user's service"));
    }
    Ok(())
}

/// The first line of every unit taskman writes, by which install and uninstall know their own.
const HEADER: &str = "# Made by taskman service install; taskman service uninstall removes it.";

/// The unit file at `file` when taskman wrote it, None when there's none, and an error when what's
/// there isn't taskman's (the user's own, or a link such as a mask): install and uninstall leave
/// those alone, before changing anything.
fn own_unit(file: &Path) -> Result<Option<String>, String> {
    match read_unit(file)? {
        Unit::None => Ok(None),
        Unit::Ours(text) => Ok(Some(text)),
        Unit::NotOurs => Err(not_taskmans(file)),
    }
}

fn not_taskmans(file: &Path) -> String {
    format!(
        "{} isn't a unit taskman made: rename or remove it, then run this again",
        crate::store::tilde(file)
    )
}

/// What's at a unit's path.
enum Unit {
    None,
    Ours(String),
    /// A file of someone else's, or not a file (a link, such as a mask).
    NotOurs,
}

/// What's at `file`; an error only when it can't be read.
fn read_unit(file: &Path) -> Result<Unit, String> {
    match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Unit::None),
        Err(e) => return Err(format!("couldn't read {}: {e}", crate::store::tilde(file))),
        Ok(m) if !m.file_type().is_file() => return Ok(Unit::NotOurs),
        Ok(_) => {}
    }
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("couldn't read {}: {e}", crate::store::tilde(file)))?;
    Ok(if text.lines().next() == Some(HEADER) { Unit::Ours(text) } else { Unit::NotOurs })
}

/// Where taskman's unit is: `file`, in the user manager's config folder, unless systemd loads one
/// taskman wrote from elsewhere (the same file reached through another path, say). Only in a
/// folder this user can write to, so never /etc's or a package's.
fn unit_file(shown: &Shown, file: PathBuf) -> PathBuf {
    let fragment = PathBuf::from(&shown.fragment);
    let writable = |dir: &Path| {
        let Ok(dir) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: access reads the NUL-terminated path it's given and writes nothing.
        unsafe { libc::access(dir.as_ptr(), libc::W_OK) == 0 }
    };
    if fragment.is_absolute()
        && fragment != file
        && fragment.parent().is_some_and(writable)
        && matches!(own_unit(&fragment), Ok(Some(_)))
    {
        fragment
    } else {
        file
    }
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
    not_root("sets up")?;
    has_systemd()?;
    let user = User::me()?;
    let shown = show(&user)?;
    let file = unit_file(&shown, unit_folder(&user)?.join(UNIT));
    let before = own_unit(&file)?;
    no_other_unit(&shown, &file)?;
    tmux_ok()?;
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
    let started = if show(&user)?.running() {
        out!("Installed again. taskman runs in the service already; the change applies when it");
        out!("next starts: quit it ({} q in it), then taskman attach starts it.", keys::prefix());
        true
    } else if let Some(who) = another_holds_the_state() {
        // The service's taskman would only stop again, held (`HELD`).
        out!("Installed, but not started: another taskman is running{who} on the same state.");
        out!("Quit it ({} q), then taskman attach starts the service.", keys::prefix());
        false
    } else {
        // A unit given up on (the start limit) starts again only once reset.
        let _ = systemctl(&["reset-failed", UNIT], CALL);
        systemctl(&["start", UNIT], CALL)?;
        out!("Installed: taskman runs in the background, in tmux.");
        true
    };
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
        let now = if started { "taskman runs now" } else { "the service is set up" };
        return Err(format!("{now}, but won't start when this machine boots: {e}"));
    }
    match linger {
        Linger::On | Linger::Turned => {
            out!("It starts when this machine boots, with nobody logged in.");
        }
        Linger::Refused(e) => {
            out!("Lingering is off ({e}), so the service stops when you log out and doesn't");
            out!("start when this machine boots: it runs only while you're logged in. To turn");
            out!("it on, run (or ask an administrator to):");
            out!("  sudo loginctl enable-linger {}", user.name);
        }
    }
    Ok(0)
}

fn uninstall() -> Result<i32, String> {
    not_root("removes")?;
    has_systemd()?;
    let user = User::me()?;
    let file = unit_folder(&user)?.join(UNIT);
    // Before anything changes: only taskman's own unit, in its own folder, is stopped and removed.
    match Installed::find(user, file, true)? {
        Some(service) => {
            not_inside("taskman service uninstall")?;
            service.remove()?;
        }
        None => out!("The taskman service isn't installed."),
    }
    Ok(0)
}

/// The service taskman set up, found for removing it (`taskman service uninstall`, and
/// `taskman uninstall` with the program).
pub struct Installed {
    user: User,
    file: PathBuf,
    text: String,
    running: bool,
}

/// The service, for `taskman uninstall`: None where there's no systemd, for root (whose service
/// isn't the user's), and where there's no unit taskman made in its folder, a unit of the user's
/// own there included, which stays. An error when it can't tell, with systemd not answering and a
/// unit file where the user manager would have read it, or when another taskman.service shadows
/// taskman's.
pub fn installed() -> Result<Option<Installed>, String> {
    // SAFETY: getuid reads no memory and can't fail.
    if unsafe { libc::getuid() } == 0 || has_systemd().is_err() {
        return Ok(None);
    }
    let asked = User::me().and_then(|user| {
        let folder = unit_folder(&user)?;
        let shown = show(&user)?;
        Ok((user, folder, shown))
    });
    match asked {
        Ok((user, folder, shown)) => Installed::find_shown(user, &shown, folder.join(UNIT), false),
        // Can't tell (systemd not answering, under su; no passwd entry): an error only when
        // there's a unit taskman wrote where install could have put it, which would be left
        // behind unseen.
        Err(e) => match usual_unit() {
            Some(file) => Err(format!(
                "{e}\nThe background service is installed ({}), and removing it needs your \
                 user's systemd",
                crate::store::tilde(&file)
            )),
            None => Ok(None),
        },
    }
}

/// A unit taskman wrote in a folder install could have used: under the shell's config folder, or
/// the passwd home's `.config`, whichever the user manager had.
fn usual_unit() -> Option<PathBuf> {
    let shell = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::store::home().join(".config"));
    let passwd = User::me().ok().map(|u| u.home.join(".config"));
    [Some(shell), passwd]
        .into_iter()
        .flatten()
        .map(|config| config.join("systemd/user").join(UNIT))
        .find(|file| matches!(own_unit(file), Ok(Some(_))))
}

/// Whether this process runs inside the service: in its tmux, or in its cgroup, as a CLI session
/// of its taskman does (which doesn't get `TMUX`). `TASKMAN_TEST_CGROUP` names the file read
/// instead of /proc/self/cgroup, so tests run inside the service don't count as in it.
pub fn inside_the_service() -> bool {
    let file = test_var("TASKMAN_TEST_CGROUP").unwrap_or("/proc/self/cgroup".into());
    let cgroup = std::fs::read_to_string(file).unwrap_or_default();
    in_the_service() || cgroup.lines().any(|l| l.ends_with(&format!("/{UNIT}")))
}

/// Fails inside the service, for `command`, which stops it: the stop would end this shell, and
/// `command` with it, part-way.
pub fn not_inside(command: &str) -> Result<(), String> {
    if inside_the_service() {
        return Err(format!(
            "this shell runs inside taskman's background service, which {command} stops: detach \
             (tmux's prefix, then d), then run it again from outside"
        ));
    }
    Ok(())
}

impl Installed {
    /// taskman's unit at `file`, unless another taskman.service runs instead. `strict`, as
    /// `taskman service uninstall` is, a unit there that taskman didn't make, or one elsewhere
    /// when there's none, is an error too; otherwise those are the user's, and stay unmentioned.
    fn find(user: User, file: PathBuf, strict: bool) -> Result<Option<Self>, String> {
        let shown = show(&user)?;
        Self::find_shown(user, &shown, file, strict)
    }

    /// `find`, with what systemd said of the unit.
    fn find_shown(
        user: User,
        shown: &Shown,
        file: PathBuf,
        strict: bool,
    ) -> Result<Option<Self>, String> {
        let file = unit_file(shown, file);
        let own = if strict { own_unit(&file)? } else { own_unit(&file).unwrap_or(None) };
        if strict || own.is_some() {
            no_other_unit(shown, &file)?;
        }
        let Some(text) = own else { return Ok(None) };
        Ok(Some(Self { user, file, text, running: shown.running() }))
    }

    /// The unit file.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Stops the service, its taskman saving and quitting as on `prefix q`, and removes it, with
    /// lingering if install turned it on; says what it did.
    pub fn remove(&self) -> Result<(), String> {
        if self.running {
            out!("Stopping taskman: it saves and quits as on {} q.", keys::prefix());
        }
        systemctl(&["disable", "--now", UNIT], STOP).map_err(|e| {
            format!(
                "couldn't stop the taskman service ({e}): systemctl --user status taskman says \
                 why; then run this again"
            )
        })?;
        std::fs::remove_file(&self.file)
            .map_err(|e| format!("couldn't remove {}: {e}", crate::store::tilde(&self.file)))?;
        systemctl(&["daemon-reload"], CALL)?;
        let _ = systemctl(&["reset-failed", UNIT], CALL);
        out!("Removed the taskman service.");
        if enabled_linger(&self.text) {
            let name = &self.user.name;
            let off = call("loginctl", &["disable-linger", "--no-ask-password", name], CALL);
            if let Err(e) = off {
                out!("Lingering, which install turned on, stays on until you run ({e}):");
                out!("  sudo loginctl disable-linger {name}");
            }
        }
        Ok(())
    }
}

fn status() -> Result<i32, String> {
    not_root("reads")?;
    has_systemd()?;
    let user = User::me()?;
    let shown = show(&user)?;
    if shown.load == "loaded" {
        ours(&user, &shown, true)?;
    }
    let (line, code) = report(&shown, monotonic_us());
    out!("{line}");
    if shown.load != "loaded" {
        return Ok(code);
    }
    match lingers(&user) {
        Some(true) => out!("Starts at boot: yes"),
        Some(false) => out!(
            "Starts at boot: no, and it stops when you log out, until you run: sudo loginctl \
             enable-linger {}",
            user.name
        ),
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

// ---- attach ---------------------------------------------------------------------------------

/// Whether `tmux_env`, the `TMUX` variable of a shell in tmux (its server's socket, the server's
/// pid and the session's number, with commas between), names the service's server: a socket
/// named `SOCKET` in tmux's folder for user `uid`, wherever `TMUX_TMPDIR` put that.
pub fn inside_service(tmux_env: &str, uid: u32) -> bool {
    // From the end: a socket's path may hold a comma.
    let mut parts = tmux_env.rsplitn(3, ',');
    let socket = match (parts.next(), parts.next(), parts.next()) {
        (Some(_), Some(_), Some(socket)) => Path::new(socket),
        _ => return false,
    };
    socket.file_name().is_some_and(|n| n == SOCKET)
        && socket.parent().and_then(Path::file_name).is_some_and(|n| *n == *format!("tmux-{uid}"))
}

/// Whether this shell runs in the service's tmux.
fn in_the_service() -> bool {
    // SAFETY: getuid reads no memory and can't fail.
    let uid = unsafe { libc::getuid() };
    std::env::var("TMUX").is_ok_and(|t| inside_service(&t, uid))
}

/// What a taskman started by hand says instead of "another taskman is already running" when the
/// one holding the state folder is the service's.
pub fn running_instead() -> Option<String> {
    if !service_taskman_holds_the_state() {
        return None;
    }
    Some(if in_the_service() {
        "it runs in this tmux already, as the background service: switch to its window with \
         tmux's prefix, then w"
            .into()
    } else {
        "it's running in the background already, as a service: attach to it with: taskman attach"
            .into()
    })
}

/// `taskman attach`.
pub fn attach(args: &[String]) -> i32 {
    crate::cli::run("attach", ATTACH_USAGE, args, |args| {
        let mut lex = Lexer::new(args, ATTACH_USAGE);
        match lex.next()? {
            None => attach_now(),
            Some(Arg::Option(_)) => Err(lex.unknown()),
            Some(Arg::Word(w)) => Err(format!("unknown argument {w}\n\n{ATTACH_USAGE}")),
        }
    })
}

/// A taskman other than the service's holds the state folder: " (pid N)", or "" when its pid can't
/// be read. The service's taskman can't start then.
fn another_holds_the_state() -> Option<String> {
    (crate::store::locked() && !service_taskman_holds_the_state())
        .then(|| lock_holder().map(|p| format!(" (pid {p})")).unwrap_or_default())
}

/// Fails when the taskman.service systemd loaded isn't one taskman wrote, in its own folder, as
/// install and uninstall check: attach and status act on taskman's alone. `read_only` for status,
/// whose failure only says it leaves the unit alone, not what to change.
fn ours(user: &User, shown: &Shown, read_only: bool) -> Result<(), String> {
    let file = unit_file(shown, unit_folder(user)?.join(UNIT));
    // Only what says the unit isn't taskman's is put as status's; a read error stays what it is.
    let not_ours = |e: String| {
        if !read_only {
            return e;
        }
        let at =
            if shown.fragment.is_empty() { file.clone() } else { shown.fragment.clone().into() };
        format!(
            "systemd runs a taskman.service that taskman didn't make ({}): leaving it alone",
            crate::store::tilde(&at)
        )
    };
    let unit = read_unit(&file)?;
    if matches!(unit, Unit::NotOurs) {
        return Err(not_ours(not_taskmans(&file)));
    }
    no_other_unit(shown, &file).map_err(not_ours)?;
    match unit {
        Unit::Ours(_) => Ok(()),
        Unit::None | Unit::NotOurs => Err(not_ours(format!(
            "systemd runs a taskman.service that taskman didn't make ({}): leaving it alone",
            crate::store::tilde(Path::new(&shown.fragment))
        ))),
    }
}

/// Whether the service, whose tmux just ended under `taskman attach`, ended other than by a quit
/// or a stop: systemd is to start it again after a failure (auto-restart, as `report` reads it),
/// or gave up. Looks for up to 2 seconds, as the supervisor ends a moment after its tmux; a start
/// of any other kind (`systemctl restart`) is looked past.
fn ended_unexpectedly(user: &User) -> bool {
    let until = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let Ok(shown) = show(user) else { return false };
        match (shown.active.as_str(), shown.sub.as_str()) {
            ("activating", "auto-restart" | "auto-restart-queued") | ("failed", _) => return true,
            ("active" | "activating" | "deactivating" | "reloading" | "refreshing", _) => {}
            _ => return false,
        }
        if std::time::Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Starts the service if it isn't running, waits for its tmux session and becomes `tmux attach`.
/// Never starts a tmux server of its own: one started here would be this login's, and end with it.
fn attach_now() -> Result<i32, String> {
    if in_the_service() {
        out!("You're attached to it already. Detach with tmux's prefix, then d.");
        return Ok(0);
    }
    not_root("attaches to")?;
    has_systemd()?;
    tmux_ok()?;
    let user = User::me()?;
    let shown = show(&user)?;
    match shown.load.as_str() {
        "loaded" => {}
        "not-found" => {
            return Err("taskman doesn't run in the background here yet: taskman service \
                        install sets it up and starts it"
                .into());
        }
        _ => return Err(report(&shown, 0).0),
    }
    ours(&user, &shown, false)?;
    if std::env::var("TMUX").is_ok_and(|t| !t.is_empty()) {
        return Err("this terminal is in tmux already: detach from it first, or nest the \
                    service's tmux in it with: TMUX= taskman attach"
            .into());
    }
    if tmux_out(&["has-session", "-t", SESSION]).is_none() {
        elsewhere()?;
        // The service's taskman would only stop again, held (`HELD`).
        if let Some(who) = another_holds_the_state() {
            return Err(format!(
                "another taskman is running{who} on the same state, so the service's can't \
                 start: quit that one ({} q), then run this again",
                keys::prefix()
            ));
        }
        let started = !shown.running();
        if started {
            let _ = systemctl(&["reset-failed", UNIT], CALL);
            systemctl(&["start", UNIT], STOP)?;
            out!("Started taskman in the background.");
        }
        wait_for_session(&user, started)?;
    }
    // -N: should the server end before this connects, tmux would otherwise start one, in this
    // login, which the service's next start would then join.
    let mut attach = Command::new("tmux");
    attach.args(["-N", "-L", SOCKET, "attach-session", "-t", SESSION]).env_remove("TMUX");
    let (code, err) = run_attached(attach)?;
    // A server that ends while attached has tmux say "[server exited]" on its output and exit 1:
    // after a quit or a stop, taskman's end and not an error, so 0; after a crash, or taskman
    // killed, systemd starts it again or gives up, which is. One gone as it connects says why on
    // stderr.
    if code != 0 && tmux_out(&["has-session", "-t", SESSION]).is_none() {
        if err.trim().is_empty() {
            if ended_unexpectedly(&user) {
                return Err("taskman in the background ended unexpectedly: journalctl --user -u \
                            taskman says why"
                    .into());
            }
            return Ok(0);
        }
        return Err(format!(
            "the service's tmux ended as this attached ({}): run taskman attach again",
            err.trim()
        ));
    }
    eprint!("{err}");
    Ok(code)
}

/// Runs the tmux client in this terminal, its error output kept for afterwards; its exit status
/// and that output. Not exec'd, so taskman can say what a failure means, so a stop (tmux's prefix,
/// then ctrl+z) stops taskman too, for the shell to see the job stopped and `fg` to continue both.
fn run_attached(mut attach: Command) -> Result<(i32, String), String> {
    // From before tmux starts, so a signal while it does isn't lost.
    proc::forward_signals_soon();
    let mut child = match attach.stderr(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(e) => {
            proc::forward_signals(0);
            return Err(format!("couldn't run tmux: {e}"));
        }
    };
    let (said, heard) = std::sync::mpsc::channel();
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut stderr, &mut text);
            let _ = said.send(text);
        });
    }
    let pid = i32::try_from(child.id()).unwrap_or(i32::MAX);
    // A signal for taskman alone (kill, timeout) goes to tmux, which detaches; taskman ends as it
    // does, rather than leave it drawing over the shell.
    proc::forward_signals(pid);
    let code = loop {
        let mut status = 0;
        // SAFETY: waitpid writes the status to a local it's given.
        let got = unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) };
        if got < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            proc::forward_signals(0);
            return Err(format!("couldn't wait for tmux: {err}"));
        }
        if libc::WIFSTOPPED(status) {
            // SAFETY: kill sends signals and touches no memory. The shell's `fg` continues this
            // process's group, tmux with it.
            unsafe {
                libc::kill(libc::getpid(), libc::SIGSTOP);
                libc::kill(pid, libc::SIGCONT);
            }
            continue;
        }
        if libc::WIFEXITED(status) {
            break libc::WEXITSTATUS(status);
        }
        break 128 + libc::WTERMSIG(status);
    };
    // A signal handled between the reap above and this is sent to a pid that's free again: harmless
    // unless the pid counter wraps round to it in that instant.
    proc::forward_signals(0);
    // A moment for the rest of its output, not longer: something tmux started may hold the pipe.
    Ok((code, heard.recv_timeout(Duration::from_secs(1)).unwrap_or_default()))
}

/// Fails when the service's taskman runs in a tmux this shell doesn't look in.
fn elsewhere() -> Result<(), String> {
    if service_taskman_holds_the_state()
        && let Some(theirs) = service_socket_elsewhere()
    {
        return Err(format!(
            "the service's tmux is at {}, but this shell looks for it in {}: TMUX_TMPDIR \
             differs. Attach with: TMUX_TMPDIR={} taskman attach",
            theirs.display(),
            socket_here().display(),
            crate::resume::quote(&tmux_tmpdir_of(&theirs).display().to_string())
        ));
    }
    Ok(())
}

/// Where this shell's tmux looks for the service's server: `TMUX_TMPDIR` or /tmp, then
/// `tmux-UID/taskman`, as tmux finds a socket named with `-L`.
fn socket_here() -> PathBuf {
    let dir = std::env::var_os("TMUX_TMPDIR").filter(|d| !d.is_empty());
    let dir = dir.map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    // SAFETY: getuid reads no memory and can't fail.
    dir.join(format!("tmux-{}", unsafe { libc::getuid() })).join(SOCKET)
}

/// The `TMUX_TMPDIR` that puts the service's socket at `socket`: two folders up.
fn tmux_tmpdir_of(socket: &Path) -> PathBuf {
    socket.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_default()
}

/// The service's socket, from its taskman's `TMUX`, when it's there and isn't where this shell
/// looks (`socket_here`): set in an interactive shell's startup file, `TMUX_TMPDIR` differs from
/// the login shell's the service started from.
fn service_socket_elsewhere() -> Option<PathBuf> {
    let pid = lock_holder()?;
    let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let tmux = env.split(|&b| b == 0).find_map(|v| v.strip_prefix(b"TMUX="))?;
    let tmux = String::from_utf8_lossy(tmux);
    let socket = PathBuf::from(tmux.rsplitn(3, ',').nth(2)?);
    if socket.file_name().is_none_or(|n| n != SOCKET) {
        return None;
    }
    use std::os::unix::fs::FileTypeExt;
    let is_socket = std::fs::metadata(&socket).is_ok_and(|m| m.file_type().is_socket());
    let same = |a: &Path, b: &Path| {
        std::fs::canonicalize(a).ok().is_some_and(|a| std::fs::canonicalize(b).ok() == Some(a))
    };
    (is_socket && !same(&socket, &socket_here())).then_some(socket)
}

/// Waits for the service's tmux session, failing with why when the service stops meanwhile.
/// `started`: whether attach started it, rather than finding it running with no session.
fn wait_for_session(user: &User, started: bool) -> Result<(), String> {
    let start = std::time::Instant::now();
    let mut said = false;
    while tmux_out(&["has-session", "-t", SESSION]).is_none() {
        let shown = show(user)?;
        if !shown.running() && shown.active != "activating" {
            let (line, _) = report(&shown, monotonic_us());
            if started {
                return Err(format!("the taskman service stopped as it started: {line}"));
            }
            if shown.result != "success" {
                return Err(format!("the taskman service {line}"));
            }
            return Err("taskman is ending (quit in another terminal, or stopped): run taskman \
                        attach again in a moment to start it"
                .into());
        }
        // Its taskman started, in a tmux this shell doesn't look in.
        elsewhere()?;
        if start.elapsed() > attach_wait() {
            return Err("the taskman service runs, but its tmux session isn't there: \
                        journalctl --user -u taskman says why"
                .into());
        }
        if !said && start.elapsed() > Duration::from_secs(2) {
            out!("Waiting for taskman to start...");
            said = true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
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

/// What the service's taskman says about how it ended, in a file in the state folder
/// (`SAID_FILE`), for the supervisor: only `prefix q` is a quit, and only taskman knows that one
/// came, while what it prints as it fails to start can be lost with its pane.
#[derive(Debug, PartialEq, Eq)]
pub enum Said {
    /// The user quit it.
    Quit,
    /// It couldn't start, saying why.
    Failed(String),
    /// It started, then stopped with an error.
    Errored(String),
}

/// The file `Said` is written to, in the state folder.
const SAID_FILE: &str = "service-ended";

impl Said {
    fn text(&self) -> String {
        match self {
            Said::Quit => "quit\n".into(),
            Said::Failed(why) => format!("failed\n{why}\n"),
            Said::Errored(why) => format!("error\n{why}\n"),
        }
    }

    fn parse(text: &str) -> Option<Said> {
        let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
        match first {
            "quit" => Some(Said::Quit),
            "failed" => Some(Said::Failed(rest.trim_end().to_string())),
            "error" => Some(Said::Errored(rest.trim_end().to_string())),
            _ => None,
        }
    }

    /// Written by the service's taskman (`PANE_FLAG`) as it ends. Best effort: unwritten, the
    /// ending counts as a failure, and systemd starts it again.
    pub fn say(&self) {
        let file = crate::store::state_dir().join(SAID_FILE);
        let _ = crate::store::write_atomic(&file, self.text().as_bytes());
    }

    /// What the last taskman said, taken so the next one starts with nothing said.
    fn take() -> Option<Said> {
        let file = crate::store::state_dir().join(SAID_FILE);
        let said = std::fs::read_to_string(&file).ok().and_then(|t| Said::parse(&t));
        let _ = std::fs::remove_file(&file);
        said
    }
}

/// How taskman ended, as far as the supervisor can tell. Not from tmux's `pane_dead_status`, which
/// tmux 3.4 sometimes never sets when its systemd support has moved the pane (seen with the user
/// bus reachable, 1 in 144 servers started at once; never without it).
#[derive(Debug, PartialEq, Eq)]
pub enum Ending {
    /// Another taskman holds the state folder; starting again won't change that.
    Held,
    /// The user quit it.
    Quit,
    /// It couldn't start.
    Failed(String),
    /// It stopped with an error.
    Errored(String),
    /// The tmux server ended first, taking the pane with it.
    ServerGone,
    /// It left its heartbeat: killed outright, or crashed.
    Crashed,
    /// It said nothing: a signal from outside the service, its terminal closed, or no room to
    /// write in the state folder.
    Unsaid,
}

impl Ending {
    /// From what's left once taskman has ended: whether another process holds the state folder's
    /// lock, what taskman said, whether the tmux server is gone, and whether the heartbeat is
    /// left (`add::left_behind`).
    pub fn read(held: bool, said: Option<Said>, server_gone: bool, heartbeat_left: bool) -> Self {
        // A quit comes first: another taskman may have started on the state meanwhile.
        match said {
            Some(Said::Quit) => Ending::Quit,
            _ if held => Ending::Held,
            Some(Said::Failed(why)) => Ending::Failed(why),
            Some(Said::Errored(why)) => Ending::Errored(why),
            None if server_gone => Ending::ServerGone,
            None if heartbeat_left => Ending::Crashed,
            None => Ending::Unsaid,
        }
    }

    /// The supervisor's exit status: 0 for a quit, which `Restart=on-failure` leaves stopped;
    /// `HELD`, which it doesn't restart (`RestartPreventExitStatus`); 1, a failure it restarts.
    pub fn status(&self) -> i32 {
        match self {
            Ending::Quit => 0,
            Ending::Held => HELD,
            _ => 1,
        }
    }

    /// What goes to the journal, for all but `Held`, which names the other taskman.
    fn says(&self) -> Option<String> {
        Some(match self {
            Ending::Quit | Ending::Held => return None,
            Ending::Failed(why) => format!("taskman couldn't start: {why}"),
            Ending::Errored(why) => format!("taskman stopped with an error: {why}"),
            Ending::ServerGone => "the tmux server ended, and taskman with it".into(),
            Ending::Crashed => format!(
                "taskman crashed or was killed (a crash is written to {})",
                crate::store::panics_log()
            ),
            Ending::Unsaid => "taskman ended without saying why".into(),
        })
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

/// The pid in the state folder's lock file: who last took the lock.
pub fn lock_holder() -> Option<i32> {
    let text = std::fs::read_to_string(crate::store::state_dir().join("lock")).ok()?;
    text.trim().parse().ok()
}

/// Whether the state folder is held by the service's taskman (one started with `PANE_FLAG`): the
/// service's, or one a supervisor that was killed left, still quitting.
pub fn service_taskman_holds_the_state() -> bool {
    crate::store::locked()
        && lock_holder().is_some_and(|pid| {
            let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            cmdline.split(|&b| b == 0).any(|arg| arg == PANE_FLAG.as_bytes())
        })
}

/// How often the supervisor looks whether taskman has ended.
const WATCH: Duration = Duration::from_millis(500);

/// How often the supervisor looks whether the server's socket is still there.
const SOCKET_WATCH: Duration = Duration::from_secs(5);

/// Has the tmux server make its socket again when it's gone. systemd-tmpfiles leaves a live
/// socket alone, but a cleaner that empties /tmp (tmpreaper, tmpwatch, a script) or a hand
/// doesn't, and the service would run on with nothing to attach to. tmux makes its socket again
/// on SIGUSR1 (tmux(1)), in a folder that must be there and this user's alone (`ours_alone`).
/// Says each change once, not every look.
fn keep_the_socket(server: Watched) {
    let socket = socket_here();
    std::thread::spawn(move || {
        let mut said: Option<String> = None;
        while !server.ended() {
            std::thread::sleep(SOCKET_WATCH);
            if server.ended() {
                break;
            }
            if socket.symlink_metadata().is_ok() {
                if said.take().is_some() {
                    eprintln!("taskman service: tmux's socket is back");
                }
                continue;
            }
            let Some(folder) = socket.parent() else { break };
            {
                use std::os::unix::fs::DirBuilderExt;
                let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder);
            }
            let says = if ours_alone(folder) {
                // SAFETY: kill sends a signal and touches no memory.
                unsafe { libc::kill(server.pid, libc::SIGUSR1) };
                "tmux's socket was removed: making it again".to_string()
            } else {
                format!(
                    "tmux's socket was removed, and its folder {} isn't yours alone: remove the \
                     folder for it to be made again",
                    folder.display()
                )
            };
            if said.as_deref() != Some(says.as_str()) {
                eprintln!("taskman service: {says}");
                said = Some(says);
            }
        }
    });
}

/// Whether `folder` is a folder (not a link) of this user's that no one else can use. Stricter
/// than tmux, which refuses only one others outside the group can use: the folder is made 0700
/// here, so anything else was changed by someone.
fn ours_alone(folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid reads no memory and can't fail.
    let uid = unsafe { libc::getuid() };
    folder.symlink_metadata().is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0)
}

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

    // What a supervisor that was killed left: its tmux server, or its taskman still quitting after
    // systemd killed the server. Either would hold the state folder.
    // Any server on the socket, whatever its sessions: one a tmux.conf made a session in, say.
    let leftover = tmux_out(&["list-sessions"]).is_some();
    if leftover {
        eprintln!(
            "taskman service: a tmux server from before (the service was killed) is still \
                   running: stopping it"
        );
        let _ = tmux_out(&["kill-server"]);
    }
    if leftover || service_taskman_holds_the_state() {
        let until = std::time::Instant::now() + Duration::from_secs(40);
        while crate::store::locked() && std::time::Instant::now() < until {
            if let Ok(Heard::Stop) = rx.recv_timeout(Duration::from_millis(200)) {
                return Ok(0);
            }
        }
    }
    // A stop that came meanwhile: no taskman to start only to stop it again.
    if let Ok(Heard::Stop) = rx.try_recv() {
        return Ok(0);
    }
    let _ = Said::take();

    // The pane's user bus: the server's own can't be reached (`NO_BUS`).
    let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    // Off before the session, whatever the user's tmux.conf says: on, the detached session, or the
    // server, would end at once. The server is the service's own, so nothing of the user's changes.
    let mut set_bus = vec![
        "start-server",
        ";",
        "set-option",
        "-g",
        "destroy-unattached",
        "off",
        ";",
        "set-option",
        "-g",
        "exit-unattached",
        "off",
        ";",
        "set-environment",
        "-g",
    ];
    match &bus {
        Some(address) => set_bus.extend(["DBUS_SESSION_BUS_ADDRESS", address.as_str()]),
        None => set_bus.extend(["-u", "DBUS_SESSION_BUS_ADDRESS"]),
    }
    set_bus.push(";");
    let mut start = tmux(&set_bus);
    start.args([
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
        "#{pane_pid} #{pid}",
        "--",
        &exe,
        PANE_FLAG,
        ";",
        // In the same command sequence as the session, so it applies before taskman can end: the
        // session stays after taskman, so a server that's gone tells its end from taskman's own.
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
    start.env("PATH", &path).env("DBUS_SESSION_BUS_ADDRESS", NO_BUS);
    let out = proc::run(&mut start, CALL).map_err(|e| format!("couldn't run tmux: {e}"))?;
    let said = String::from_utf8_lossy(&out.stdout);
    let pids: Vec<i32> = said.split_whitespace().filter_map(|p| p.parse().ok()).collect();
    let [pid, server] = pids[..] else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("tmux didn't start taskman: {err}"));
    };
    let taskman = Watched::new(pid);
    keep_the_socket(Watched::new(server));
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
    let holder = lock_holder();
    let held = crate::store::locked() && holder != Some(pid);
    let server_gone = tmux_out(&["has-session", "-t", SESSION]).is_none();
    let end = Ending::read(held, Said::take(), server_gone, crate::add::left_behind());
    if end == Ending::Held {
        let who = holder.map(|p| format!(" (pid {p})")).unwrap_or_default();
        eprintln!(
            "taskman service: {}",
            crate::store::already_running(&crate::store::state_dir(), &who)
        );
    } else if let Some(says) = end.says()
        // Stopping, taskman's ending is the supervisor's doing; but not a failed start.
        && (!stopping || matches!(end, Ending::Failed(_) | Ending::Errored(_)))
    {
        eprintln!("taskman service: {}", crate::untrusted::clean(&says));
    }
    let status = end.status();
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
    fn spans_in_words() {
        let words = |s| span_words(s);
        assert_eq!(words("10min").as_deref(), Some("10 minutes"));
        assert_eq!(words("1min").as_deref(), Some("1 minute"));
        assert_eq!(words("1min 30s").as_deref(), Some("90 seconds"));
        assert_eq!(words("2h").as_deref(), Some("2 hours"));
        assert_eq!(words("1d").as_deref(), Some("24 hours"));
        assert_eq!(words("10s").as_deref(), Some("10 seconds"));
        for odd in
            ["", "infinity", "0", "500ms", "10", "min", "1min 500ms", "99999999999999999999h"]
        {
            assert_eq!(words(odd), None, "{odd}");
        }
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
        let gave_up = "stopped: it was started 5 times in 10 minutes, so systemd stopped starting \
                       it. journalctl --user -u taskman says why; taskman attach starts it again";
        // A start by hand the limit refused, the unit not failed before.
        assert_eq!(
            report_of("LoadState=loaded\nActiveState=failed\nResult=start-limit-hit\n").0,
            gave_up
        );
        // An auto-restart refused at the limit: the crash's own result, kept.
        let limited = "LoadState=loaded\nActiveState=failed\nResult=exit-code\nExecMainStatus=1\n\
                       NRestarts=5\nStartLimitBurst=5\nStartLimitIntervalUSec=10min\n";
        assert_eq!(report_of(limited).0, gave_up);
        // A systemd that doesn't say its limit: the unit's own, 5 in 10 minutes.
        let unsaid = "LoadState=loaded\nActiveState=failed\nResult=exit-code\nNRestarts=5\n";
        assert_eq!(report_of(unsaid).0, gave_up);
        assert!(report_of(&unsaid.replace("=5", "=4")).0.starts_with("stopped: it failed"));
        // Fewer restarts than that is a failure of another kind.
        assert_eq!(
            report_of(&limited.replace("NRestarts=5", "NRestarts=4")).0,
            "stopped: it failed (exit-code). journalctl --user -u taskman says why; taskman \
             attach starts it again"
        );
        // A limit a drop-in changed is read from systemd.
        let changed = limited
            .replace("NRestarts=5", "NRestarts=3")
            .replace("StartLimitBurst=5", "StartLimitBurst=3")
            .replace("=10min", "=1min 30s");
        assert!(report_of(&changed).0.starts_with("stopped: it was started 3 times in 90 seconds"));
        let forever = changed.replace("=1min 30s", "=infinity");
        assert!(report_of(&forever).0.starts_with("stopped: it was started 3 times too quickly"));
        // No limit, by a drop-in's 0 for either: only a failure, however many restarts.
        for off in [limited.replace("Burst=5", "Burst=0"), limited.replace("=10min", "=0")] {
            assert!(report_of(&off).0.starts_with("stopped: it failed (exit-code)"), "{off}");
        }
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
        let read = |held, said, gone, left| Ending::read(held, said, gone, left);
        let failed = || Some(Said::Failed("couldn't read config.json".into()));
        // The user's quit is a quit, even with another taskman started on the state since.
        assert_eq!(read(true, Some(Said::Quit), false, false), Ending::Quit);
        assert_eq!(read(false, Some(Said::Quit), true, false), Ending::Quit);
        // Otherwise another taskman on the state comes first: this one can't start.
        assert_eq!(read(true, None, true, true), Ending::Held);
        assert_eq!(read(true, failed(), false, false), Ending::Held);
        // A failed start or an error is a failure, whatever else it left.
        assert_eq!(read(false, failed(), false, false).status(), 1);
        assert!(matches!(read(false, failed(), true, true), Ending::Failed(_)));
        // Unsaid: a signal from elsewhere, the server gone, a kill or crash. All restart.
        assert_eq!(read(false, None, true, false), Ending::ServerGone);
        assert_eq!(read(false, None, false, true), Ending::Crashed);
        assert_eq!(read(false, None, false, false), Ending::Unsaid);
        let errored = read(false, Some(Said::Errored("broken pipe".into())), false, true);
        assert_eq!(errored.says().unwrap(), "taskman stopped with an error: broken pipe");
        let statuses = [Ending::Quit, Ending::Held, Ending::Unsaid, Ending::Crashed, errored];
        assert_eq!(statuses.map(|e| e.status()), [0, HELD, 1, 1, 1]);
        assert_eq!(Ending::Quit.says(), None);
        assert_eq!(Ending::Held.says(), None);
        assert_eq!(
            read(false, failed(), false, false).says().unwrap(),
            "taskman couldn't start: couldn't read config.json"
        );
    }

    #[test]
    fn reads_tmux_versions() {
        assert_eq!(tmux_version("tmux 3.4\n"), Some((3, 4)));
        assert_eq!(tmux_version("tmux 3.2a"), Some((3, 2)));
        assert_eq!(tmux_version("tmux 3.1c"), Some((3, 1)));
        assert_eq!(tmux_version("tmux next-3.6"), Some((3, 6)));
        assert_eq!(tmux_version("tmux 2.7"), Some((2, 7)));
        // A build from tmux's repository, or a system's own numbering: not refused for it.
        assert_eq!(tmux_version("tmux master"), None);
        assert_eq!(tmux_version("tmux openbsd-7.4"), None);
        assert_eq!(tmux_version(""), None);
        assert!(Some((3, 1)) < Some(TMUX_MIN) && Some((3, 10)) > Some(TMUX_MIN));
    }

    #[test]
    fn inside_the_services_tmux() {
        assert!(inside_service("/tmp/tmux-1000/taskman,4321,0", 1000));
        assert!(inside_service("/run/a,b/tmux-1000/taskman,4321,0", 1000));
        // Another server, another user's, or no tmux at all.
        assert!(!inside_service("/tmp/tmux-1000/default,4321,0", 1000));
        assert!(!inside_service("/tmp/tmux-1001/taskman,4321,0", 1000));
        assert!(!inside_service("/tmp/tmux-1000/taskman", 1000));
        assert!(!inside_service("", 1000));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// Any version tmux numbers is read back; nothing it prints makes it panic.
        #[test]
        fn tmux_versions_round_trip(
            major in 0u32..100, minor in 0u32..100, suffix in "[a-z]?", junk in "\\PC*"
        ) {
            let text = format!("tmux {major}.{minor}{suffix}");
            prop_assert_eq!(tmux_version(&text), Some((major, minor)));
            let _ = tmux_version(&junk);
        }

        /// The service's socket is found wherever it is, and nothing else is taken for it.
        #[test]
        fn finds_the_services_socket(
            folder in "(/[a-z,. ]{1,8}){0,3}",
            name in "[a-z,-]{1,10}",
            uid in 0u32..70000,
            pid in 1u32..1_000_000,
            session in 0u32..50,
        ) {
            let ours = format!("{folder}/tmux-{uid}/taskman,{pid},{session}");
            prop_assert!(inside_service(&ours, uid));
            let other = format!("{folder}/tmux-{uid}/{name},{pid},{session}");
            prop_assert_eq!(inside_service(&other, uid), name == "taskman");
        }
    }

    #[test]
    fn what_taskman_said() {
        let all = [
            Said::Quit,
            Said::Failed("bad\nfile".into()),
            Said::Failed(String::new()),
            Said::Errored("no terminal".into()),
        ];
        for said in all {
            assert_eq!(Said::parse(&said.text()), Some(said));
        }
        assert_eq!(Said::parse(""), None);
        assert_eq!(Said::parse("quitting\n"), None);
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
