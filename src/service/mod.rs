//! `taskman service`: taskman as a background service, in a tmux session on a socket of its own,
//! for the user to attach to over ssh (`taskman attach`). What differs between the service managers
//! that run it is behind `Manager`: `systemd` on Linux, `launchd` on macOS. This file holds what
//! they share: the commands' front, attach, and the supervisor the service runs, which starts
//! taskman in tmux and ends as it did.

use crate::cli::{Arg, Lexer, out};
use crate::{keys, proc, process};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub mod detach;
mod launchd;
mod systemd;
mod tokens;

/// `taskman service`'s usage, with what `manager` says of where and when the service runs.
fn usage(manager: &dyn Manager) -> String {
    format!(
        "Usage: taskman service install|uninstall|status

{}
Attach to it over ssh with: taskman attach

  install    set it up and start it. Its sessions get this shell's PATH; run install again
             after changing it
  uninstall  stop it, as quitting taskman would, and remove it
  status     whether it runs, and since when",
        manager.about()
    )
}

/// `taskman attach`'s usage.
fn attach_usage() -> String {
    format!(
        "Usage: taskman attach

Attaches this terminal to taskman running in the background (taskman service install), starting
it first if it's stopped. Detach with {p} q, then d, or tmux's prefix, then d: taskman runs on.

The same by hand, once it runs: tmux -N -L {} attach -t {SESSION}",
        label(),
        p = keys::prefix(),
    )
}

/// A variable the tests set (`TASKMAN_TEST_…`), read in debug builds only: a release never acts on
/// one.
pub fn test_var(name: &str) -> Option<std::ffi::OsString> {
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

/// The name of the tmux socket (as `tmux -L` names one) the service's server listens on. One of
/// its own, so the service never joins a tmux server an ssh login started, whose processes end
/// with that login, and attaching never starts a server inside the login. `taskman-dev` but in a
/// release (`update::released`), so a build from source, its tests included, never names an
/// installed service's server.
pub fn label() -> &'static str {
    if crate::update::released() { "taskman" } else { "taskman-dev" }
}

/// The tmux session taskman runs in, on `label`'s socket.
pub const SESSION: &str = "taskman";

/// The supervisor's exit status, for systemd, when another taskman holds the state folder: a
/// restart can't change that, so the unit doesn't restart on it (`RestartPreventExitStatus`).
/// EX_TEMPFAIL. launchd gets 0 (`Manager::exit_status`).
pub const HELD: i32 = 75;

/// What the supervisor starts taskman with, marking it as the service's: it runs as it would
/// without, and quits with `HELD` when another taskman holds the state folder.
pub const PANE_FLAG: &str = "--service-pane";

/// What systemd tells the process it starts about the service (systemd.exec(5), "Environment
/// Variables Set or Propagated by the Service Manager"), which would reach every pane of the tmux
/// server and every CLI in them: tmux clears only `LISTEN_*`, a program seeing `JOURNAL_STREAM` may
/// log as if to the journal, and one using `MEMORY_PRESSURE_WATCH` would watch the service's memory
/// rather than its own. Not those every login has too (`PATH`, `HOME`, `XDG_RUNTIME_DIR`).
/// launchd's for its job (`XPC_SERVICE_NAME` says the job's label, which a program may take for its
/// own) are dropped likewise.
const MANAGER_ENV: &[&str] = &[
    "XPC_SERVICE_NAME",
    "XPC_FLAGS",
    "LaunchInstanceID",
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

/// Has the service's tmux send colours on as taskman wrote them, `38;5;N`, not as terminfo's
/// `setaf` and `setab` give the first 16 (`30`-`37`, `90`-`97`), which Windows Terminal brightens
/// in bold text: see "The user's tmux.conf, with three exceptions" in docs/design.md. For every
/// terminal, at an index of its own (`COLOURS_SLOT`) past those a tmux.conf would use, as tmux
/// applies them in the order of their index.
const COLOURS_AS_SENT: &str = "*:setaf=\\E[38;5;%p1%dm:setab=\\E[48;5;%p1%dm";

/// Where `COLOURS_AS_SENT` goes. Not appended (`-a`), which takes the first free index: one a
/// tmux.conf left free below its own would put it first, and the tmux.conf's would win.
const COLOURS_SLOT: &str = "terminal-overrides[9999]";

/// How many starts the service is allowed in `START_MINUTES` before it's given up on, every start
/// counted, not only the restarts after a crash: systemd's start limit for the unit
/// (systemd.unit(5)), or the supervisor's own where the manager has none (`Starts`).
const START_BURST: u32 = 5;
const START_MINUTES: u32 = 10;

/// How long a call to tmux or to the service manager may take.
const CALL: Duration = Duration::from_secs(20);

// ---- the commands ---------------------------------------------------------------------------

/// What differs between the service managers that run the service, each a type of its own:
/// `systemd::Systemd` on Linux, `launchd::Launchd` on macOS. The rest (the supervisor, its tmux,
/// attach, what status says of a `State`) is shared.
trait Manager {
    /// Where and when the service runs, for the usage: lines of up to 100 columns.
    fn about(&self) -> &'static str;
    /// `taskman service install`.
    fn install(&self) -> Result<i32, String>;
    /// `taskman service uninstall`.
    fn uninstall(&self) -> Result<i32, String>;
    /// `taskman service status`.
    fn status(&self) -> Result<i32, String>;
    /// The service, for `taskman uninstall` (`installed`).
    fn installed(&self) -> Result<Option<Installed>, String>;
    /// Fails, saying why, unless this machine runs the manager.
    fn here(&self) -> Result<(), String>;
    /// taskman's service, for attach; an error when it isn't installed, or isn't taskman's.
    fn found(&self) -> Result<Box<dyn Found>, String>;
    /// Whether the manager runs this process as part of the service, as it does a CLI session of
    /// the service's taskman, which has no `TMUX`.
    fn runs_this_process(&self) -> bool;
    /// Where to read what went wrong, as the end of a sentence: "journalctl ... says why".
    fn log(&self) -> String;
    /// The supervisor's exit status when taskman ended as `end`, which tells the manager whether
    /// to start it again.
    fn exit_status(&self, end: &Ending) -> i32;
    /// Whether the supervisor counts its own starts, and gives up after too many, as the manager
    /// doesn't (`Starts`).
    fn limits_starts(&self) -> bool;
    /// What the manager calls this start of the service, in the supervisor: what a record of its
    /// stop is kept under (`StoppedRun`). None where attach doesn't start the service again.
    fn run_id(&self) -> Option<String>;
    /// The file install wrote (unit or agent), found by reading files only, never by asking the
    /// manager, which may be slow to answer: for the shell it records (`service_shell`).
    fn written(&self) -> Option<PathBuf>;
    /// The PATH the manager starts the service's login shell with, as it is after a reboot:
    /// install checks the tokens from it (`tokens::warn`).
    fn login_path(&self) -> &'static str;
}

/// taskman's service as attach found it.
trait Found {
    /// Whether it ran when found.
    fn running(&self) -> bool;
    /// Starts it, one given up on included.
    fn start(&self) -> Result<(), String>;
    /// What the manager says of it now.
    fn state(&self) -> Result<State, String>;
    /// Whether the service, whose tmux just ended under `taskman attach`, ended other than by a
    /// quit or a stop.
    fn ended_unexpectedly(&self) -> bool;
    /// Whether it was stopping when found, as the manager tells.
    fn stopping(&self) -> bool;
    /// Waits for a stop under way to end; an error when the manager is shutting down itself, or
    /// the stop takes too long.
    fn wait_stopped(&self) -> Result<(), String>;
    /// The service's last start as the manager names it (`Manager::run_id`), ended or not.
    fn run(&self) -> Option<String>;
    /// Whether its start `run` was ended by a stop, not a quit or a failure (`StoppedRun`), and
    /// nothing is starting it again or removing it: then attach starts it. Waits for the
    /// supervisor to end first, which it does a moment after its tmux.
    fn stopped(&self, run: Option<&str>) -> Result<bool, String>;
    /// The taskman the service runs, as install recorded it, when that can be read.
    fn program(&self) -> Option<String>;
}

/// What the manager says of the service, for `taskman service status` and attach.
#[derive(Debug, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    /// The manager can't load it: the whole line, saying what to run.
    Broken(String),
    Running {
        /// How long since it started, when the manager says.
        for_secs: Option<u64>,
        /// How many times it was started again after a crash.
        restarts: u32,
    },
    Starting,
    /// It crashed, and starts again within this many seconds.
    Restarting(u32),
    /// It's stopping; `failed`, after a failure.
    Stopping {
        failed: bool,
    },
    Stopped(Stop),
}

/// Why the service is stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    /// taskman was quit.
    Quit,
    /// Another taskman held the state, so the service's couldn't start (`HELD`).
    Held,
    /// It was started too often: "it was started 5 times in 10 minutes, so systemd stopped
    /// starting it".
    GaveUp(String),
    /// It failed in another way, as the manager puts it ("exit-code").
    Failed(String),
    /// Stopped, taskman didn't quit in time, so the supervisor stopped its tmux server.
    Forced,
}

impl State {
    /// Whether attach should go on waiting for its tmux session.
    fn coming(&self) -> bool {
        matches!(self, State::Running { .. } | State::Starting | State::Restarting(_))
    }

    /// Whether it stopped, or is stopping, after a failure, or the manager no longer has it as
    /// it was (not installed, can't load it): anything but a quit, which attach puts as one.
    fn failed(&self) -> bool {
        match self {
            State::Stopping { failed } => *failed,
            State::Stopped(stop) => *stop != Stop::Quit,
            State::NotInstalled | State::Broken(_) => true,
            State::Running { .. } | State::Starting | State::Restarting(_) => false,
        }
    }
}

/// What `taskman service status` says of `state`, and its exit status, as `systemctl is-active`
/// gives them: 0 running, 3 not, 4 not installed. `log` says where to read why it failed.
pub fn report(state: &State, log: &str) -> (String, i32) {
    const AGAIN: &str = "taskman attach starts it again";
    let line = match state {
        State::NotInstalled => {
            return ("not installed: taskman service install sets it up".into(), 4);
        }
        State::Running { for_secs, restarts } => {
            let mut line = match for_secs {
                Some(secs) => {
                    let ago = crate::util::ago_words(i64::try_from(*secs).unwrap_or(i64::MAX));
                    format!("running, started {ago}")
                }
                None => "running".to_string(),
            };
            match restarts {
                0 => {}
                1 => line.push_str(" (restarted once after a crash)"),
                n => line.push_str(&format!(" (restarted {n} times after a crash)")),
            }
            return (line, 0);
        }
        State::Broken(line) => line.clone(),
        State::Restarting(secs) => format!("restarting after a crash, in {secs}s or less"),
        State::Starting => "starting".into(),
        State::Stopping { .. } => "stopping".into(),
        State::Stopped(Stop::Held) => "stopped: another taskman was running on the same state. \
            Quit that one, then: taskman attach"
            .into(),
        State::Stopped(Stop::GaveUp(why)) => format!("stopped: {why}. {log}; {AGAIN}"),
        State::Stopped(Stop::Quit) => format!("stopped: taskman was quit; {AGAIN}"),
        State::Stopped(Stop::Forced) => format!(
            "stopped by force after {STOP_LIMIT_SECS}s: taskman didn't quit in time. {log}; {AGAIN}"
        ),
        State::Stopped(Stop::Failed(how)) => format!("stopped: it failed ({how}). {log}; {AGAIN}"),
    };
    (line, 3)
}

/// Fails, saying why, when the service in `state` has stopped while attach waits for its tmux
/// session. `started`: whether attach started it, rather than finding it running with no session.
fn stopped(state: &State, started: bool, log: &str) -> Result<(), String> {
    if state.coming() {
        return Ok(());
    }
    let (line, _) = report(state, log);
    if started {
        return Err(format!("the taskman service stopped as it started: {line}"));
    }
    if state.failed() {
        return Err(format!("the taskman service {line}"));
    }
    Err(ENDING.into())
}

/// The manager that runs the service here: launchd on macOS, systemd elsewhere.
/// `TASKMAN_TEST_MANAGER` (launchd or systemd) picks one in tests, so tests/service.rs runs
/// launchd's against a fake launchctl on Linux too.
fn manager() -> Box<dyn Manager> {
    match test_var("TASKMAN_TEST_MANAGER").as_ref().and_then(|v| v.to_str()) {
        Some("launchd") => Box::new(launchd::Launchd),
        Some("systemd") => Box::new(systemd::Systemd),
        _ if cfg!(target_os = "macos") => Box::new(launchd::Launchd),
        _ => Box::new(systemd::Systemd),
    }
}

/// The variable the supervisor sets to its pid in its tmux server's environment, which every pane
/// and CLI session in it inherits: how a process tells it's inside the service where the manager
/// has no other way (launchd).
const SERVICE_VAR: &str = "TASKMAN_SERVICE_SUPERVISOR";

/// What attach says when the service isn't installed.
const NOT_INSTALLED: &str = "taskman doesn't run in the background here yet: taskman service \
     install sets it up and starts it";

/// What attach says when the service it found running stopped before its tmux session came.
const ENDING: &str = "taskman is ending (quit in another terminal, or stopped): run taskman attach \
     again in a moment to start it";

pub fn run(args: &[String]) -> i32 {
    let manager = manager();
    let usage = usage(manager.as_ref());
    crate::cli::run("service", &usage, args, |args| {
        let mut lex = Lexer::new(args, &usage);
        let mut command = None;
        while let Some(arg) = lex.next()? {
            match arg {
                Arg::Word(w) if command.is_none() => command = Some(w),
                Arg::Word(w) => return Err(format!("unknown argument {w}\n\n{usage}")),
                Arg::Option(_) => return Err(lex.unknown()),
            }
        }
        match command {
            Some("install") => manager.install().inspect(|&code| {
                if code == 0 {
                    tokens::warn();
                }
            }),
            Some("uninstall") => manager.uninstall(),
            Some("status") => {
                let code = manager.status()?;
                // What its status can't see: a service attach here can't reach. Looked for once
                // the service's taskman runs, as attach does (`session_there`).
                if service_taskman_holds_the_state()
                    && !session_there()
                    && let Ok(service) = manager.found()
                    && let Some(other) = other_build(service.as_ref())
                {
                    out!("{}", other.status_line());
                }
                Ok(code)
            }
            Some(other) => Err(format!("unknown command service {other}\n\n{usage}")),
            None => Err(format!("say what to do\n\n{usage}")),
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

/// The service taskman set up, found for removing it (`taskman service uninstall`, and
/// `taskman uninstall` with the program).
pub struct Installed(Box<dyn Installation>);

/// What `Installed` is for each manager.
trait Installation {
    /// The file that sets it up (systemd's unit file, say).
    fn file(&self) -> &Path;
    /// Stops the service, its taskman saving and quitting as on `prefix q`, and removes it; says
    /// what it did.
    fn remove(&self) -> Result<(), String>;
}

impl Installed {
    pub fn file(&self) -> &Path {
        self.0.file()
    }

    pub fn remove(&self) -> Result<(), String> {
        self.0.remove()
    }
}

/// The service, for `taskman uninstall`: None where its manager doesn't run, for root (whose
/// service isn't the user's), and where taskman set up none; an error when it can't tell.
pub fn installed() -> Result<Option<Installed>, String> {
    manager().installed()
}

/// Whether this process runs inside the service: in its tmux, or one the manager runs as part of
/// it, as a CLI session of its taskman (which doesn't get `TMUX`).
pub fn inside_the_service() -> bool {
    in_the_service() || manager().runs_this_process()
}

/// Fails inside the service, for `command`, which stops it: the stop would end this shell, and
/// `command` with it, part-way.
pub fn not_inside(command: &str) -> Result<(), String> {
    if inside_the_service() {
        return Err(format!(
            "this shell runs inside taskman's background service, which {command} stops: detach \
             ({} q, then d, or tmux's prefix, then d), then run it again from outside",
            keys::prefix()
        ));
    }
    Ok(())
}

// ---- what every manager's service runs ------------------------------------------------------

/// Login shells the service starts taskman through: those that take `-l -c` and quote as sh does.
/// Any other (fish, csh, nushell) gets `/bin/sh -l`, which reads `~/.profile`.
const POSIX_SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "mksh", "yash"];

/// Whether a PATH can go in the service's command line: one line of text, which any PATH a shell
/// has should be.
fn usable_path(path: &str) -> bool {
    !path.is_empty() && !path.chars().any(char::is_control)
}

/// The shell the service runs: `shell` when it's a POSIX one at a path that needs no quoting, as
/// systemd takes the program unquoted; `/bin/sh` otherwise.
fn login_shell(shell: &Path) -> &str {
    let posix =
        shell.file_name().and_then(|n| n.to_str()).is_some_and(|n| POSIX_SHELLS.contains(&n));
    match shell.to_str() {
        Some(s) if posix && s.starts_with('/') && s.chars().all(plain) => s,
        _ => "/bin/sh",
    }
}

/// The shell the service starts taskman through: the one its unit or agent records, which install
/// wrote (a `chsh` since changes nothing until install runs again); else, when that can't be read,
/// the one install would write now, from passwd (`/bin/sh` without even that).
pub fn service_shell() -> String {
    let recorded = manager().written().and_then(|f| std::fs::read_to_string(f).ok());
    recorded.as_deref().and_then(recorded_shell).unwrap_or_else(|| {
        login_shell(&User::me().map(|u| u.shell).unwrap_or_default()).to_string()
    })
}

/// The shell in a unit's `ExecStart=` (`systemd::unit_text`), or after `LOGIN_FLAG` in an agent's
/// arguments (`launchd::plist_text`): only one `login_shell` would write, which needs no
/// unquoting. Anything else, as from a unit edited by hand, is None.
fn recorded_shell(text: &str) -> Option<String> {
    let unit = text.lines().find_map(|l| l.strip_prefix("ExecStart="));
    let shell = match unit {
        Some(start) => start.split_whitespace().next()?,
        None => {
            let flag = format!("<string>{LOGIN_FLAG}</string>");
            let after = &text[text.find(&flag)? + flag.len()..];
            let after = &after[after.find("<string>")? + "<string>".len()..];
            &after[..after.find("</string>")?]
        }
    };
    (login_shell(Path::new(shell)) == shell).then(|| shell.to_string())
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

/// The installing shell's `path`, as the service carries it: the folders in it that exist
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

// ---- attach ---------------------------------------------------------------------------------

/// Whether `tmux_env`, the `TMUX` variable of a shell in tmux (its server's socket, the server's
/// pid and the session's number, with commas between), names the service's server: a socket
/// named `label()` in tmux's folder for user `uid`, wherever `TMUX_TMPDIR` put that.
pub fn inside_service(tmux_env: &str, uid: u32) -> bool {
    service_socket(tmux_env, uid).is_some()
}

/// The service's socket in `tmux_env`, when it names the service's server (`inside_service`).
fn service_socket(tmux_env: &str, uid: u32) -> Option<&Path> {
    // From the end: a socket's path may hold a comma.
    let mut parts = tmux_env.rsplitn(3, ',');
    let socket = match (parts.next(), parts.next(), parts.next()) {
        (Some(_), Some(_), Some(socket)) => Path::new(socket),
        _ => return None,
    };
    let ours = socket.file_name().is_some_and(|n| n == label())
        && socket.parent().and_then(Path::file_name).is_some_and(|n| *n == *format!("tmux-{uid}"));
    ours.then_some(socket)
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
    let usage = attach_usage();
    crate::cli::run("attach", &usage, args, |args| {
        let mut lex = Lexer::new(args, &usage);
        match lex.next()? {
            None => attach_now(),
            Some(Arg::Option(_)) => Err(lex.unknown()),
            Some(Arg::Word(w)) => Err(format!("unknown argument {w}\n\n{usage}")),
        }
    })
}

/// A taskman other than the service's holds the state folder: " (pid N)", or "" when its pid can't
/// be read. The service's taskman can't start then.
fn another_holds_the_state() -> Option<String> {
    (crate::store::locked() && !service_taskman_holds_the_state())
        .then(|| lock_holder().map(|p| format!(" (pid {p})")).unwrap_or_default())
}

/// How soon after attaching a stop of the service has attach start it again: long enough for one
/// that came as it attached, as early in boot. `TASKMAN_TEST_ATTACH_SOON_MS` changes it in tests.
fn attach_soon() -> Duration {
    let ms = test_var("TASKMAN_TEST_ATTACH_SOON_MS").and_then(|v| v.to_str()?.parse().ok());
    ms.map_or(Duration::from_secs(10), Duration::from_millis)
}

/// Starts the service if it isn't running, waits for its tmux session and becomes `tmux attach`.
/// Never starts a tmux server of its own: one started here would be this login's, and end with it.
/// A service that's stopping, or is stopped as this attaches, is started again, once at most.
fn attach_now() -> Result<i32, String> {
    if in_the_service() {
        out!(
            "You're attached to it already. Detach with {} q, then d, or tmux's prefix, then d.",
            keys::prefix()
        );
        return Ok(0);
    }
    not_root("attaches to")?;
    let manager = manager();
    manager.here()?;
    tmux_ok()?;
    let mut service = manager.found()?;
    if std::env::var("TMUX").is_ok_and(|t| !t.is_empty()) {
        return Err("this terminal is in tmux already: detach from it first, or nest the \
                    service's tmux in it with: TMUX= taskman attach"
            .into());
    }
    let mut start_again = true;
    // Its session may still be there, but would end under this.
    if service.stopping() {
        out!("Waiting for taskman to stop, to start it again...");
        service.wait_stopped()?;
        service = manager.found()?;
        start_again = false;
    }
    let (code, err) = loop {
        if !session_there() {
            let started = bring_up(service.as_ref())?;
            if let Err(e) = wait_for_session(service.as_ref(), started, &manager.log()) {
                if start_again {
                    service.wait_stopped()?;
                    if service.stopped(service.run().as_deref())? {
                        start_again = false;
                        service = manager.found()?;
                        continue;
                    }
                }
                return Err(e);
            }
        }
        let run = service.run();
        let since = std::time::Instant::now();
        // -N: should the server end before this connects, tmux would otherwise start one, in this
        // login, which the service's next start would then join.
        let mut attach = Command::new("tmux");
        attach.arg("-N").arg("-S").arg(socket_here()).args(["attach-session", "-t", SESSION]);
        attach.env_remove("TMUX");
        let (code, err) = run_attached(attach)?;
        if code == 0 || session_there() {
            break (code, err);
        }
        if start_again && since.elapsed() < attach_soon() && service.stopped(run.as_deref())? {
            start_again = false;
            service = manager.found()?;
            continue;
        }
        // A server that ends while attached has tmux say "[server exited]" on its output and exit
        // 1: after a quit or a stop, taskman's end and not an error, so 0; after a crash, or
        // taskman killed, the manager starts it again or gives up, which is. One gone as it
        // connects says why on stderr.
        if err.trim().is_empty() {
            if service.ended_unexpectedly() {
                return Err(format!(
                    "taskman in the background ended unexpectedly: {}",
                    manager.log()
                ));
            }
            return Ok(0);
        }
        return Err(format!(
            "the service's tmux ended as this attached ({}): run taskman attach again",
            err.trim()
        ));
    };
    eprint!("{err}");
    Ok(code)
}

/// Starts the service unless it runs; whether it did. Fails when its session can't come here.
fn bring_up(service: &dyn Found) -> Result<bool, String> {
    refuse_other_build(service)?;
    elsewhere()?;
    // The service's taskman would only stop again, held (`HELD`).
    if let Some(who) = another_holds_the_state() {
        return Err(format!(
            "another taskman is running{who} on the same state, so the service's can't start: \
             quit that one ({} q), then run this again",
            keys::prefix()
        ));
    }
    let started = !service.running();
    if started {
        service.start()?;
        out!("Started taskman in the background.");
    }
    Ok(started)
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

/// A service whose tmux has the name the other kind of build gives it (`label`), so attach here
/// can't reach it: a release's, attached to from a build from source, or the other way round, with
/// both installed; or one from before this taskman replaced the file the service runs (a
/// `cargo install` over v0.1.51, whose tmux was always `taskman`, say), or before `taskman service
/// install` named this one.
struct OtherBuild {
    /// Its tmux's name.
    name: &'static str,
    /// Whether the taskman the service runs next, as install recorded it, is this one.
    this_one: bool,
    /// That taskman, when it can be read.
    program: Option<String>,
    /// What the service's taskman is ("a release", "a build from source"), and what this one is.
    theirs: &'static str,
    ours: &'static str,
}

impl OtherBuild {
    /// How to start the service afresh, so it runs the taskman it names.
    fn afresh(&self) -> String {
        afresh(self.name)
    }

    /// What it runs: the program and what it is, or what it is.
    fn runs(&self) -> String {
        match &self.program {
            Some(p) => format!("{}, {}", crate::resume::quote(p), self.theirs),
            None => self.theirs.into(),
        }
    }

    /// What attach says.
    fn attach_error(&self) -> String {
        if self.this_one {
            return format!(
                "the service's tmux is -L {}, from a taskman started before this one was \
                 installed: start it afresh ({})",
                self.name,
                self.afresh()
            );
        }
        let with = match &self.program {
            Some(p) => format!("; or attach with: {} attach", crate::resume::quote(p)),
            None => String::new(),
        };
        format!(
            "the service runs {} (its tmux is -L {}), and this taskman is {}: to switch, run \
             taskman service install with this one, then start the service afresh ({}){with}",
            self.runs(),
            self.name,
            self.ours,
            self.afresh(),
        )
    }

    /// What status says.
    fn status_line(&self) -> String {
        if self.this_one {
            return format!(
                "The service's tmux is -L {}, from a taskman started before this one was \
                 installed, so taskman attach can't reach it: start it afresh ({}).",
                self.name,
                self.afresh()
            );
        }
        format!(
            "The service runs {} (its tmux is -L {}), which this taskman, {}, can't attach to: \
             run taskman service install with this one, then start it afresh ({}).",
            self.runs(),
            self.name,
            self.ours,
            self.afresh()
        )
    }
}

/// How to start the service afresh, its tmux server named `name`: from inside it, which attach
/// can't always reach.
fn afresh(name: &str) -> String {
    format!(
        "attach to it with: tmux -N -L {name} attach -t {SESSION}, quit taskman there, then run \
         taskman attach"
    )
}

/// The service, when its tmux has the other kind of build's name: its socket, beside where this
/// taskman looks for the service's, takes a connection.
fn other_build(service: &dyn Found) -> Option<OtherBuild> {
    let (name, theirs, ours) = match label() {
        "taskman" => ("taskman-dev", "a build from source", "a release"),
        _ => ("taskman", "a release", "a build from source"),
    };
    let socket = socket_here().with_file_name(name);
    std::os::unix::net::UnixStream::connect(&socket).ok()?;
    // By their real paths: macOS doesn't always resolve current_exe's.
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let this = std::env::current_exe().ok().and_then(|e| real(&e));
    let program = service.program();
    let this_one = this.is_some() && program.as_deref().and_then(|p| real(Path::new(p))) == this;
    Some(OtherBuild { name, this_one, program, theirs, ours })
}

/// Fails, saying what to do, when the service is the other kind of build's (`other_build`):
/// without this, attach would wait for a session under its own name that never comes.
fn refuse_other_build(service: &dyn Found) -> Result<(), String> {
    // Not while a server may be starting there, whose first client this connection would be.
    if !service_taskman_holds_the_state() {
        return Ok(());
    }
    match other_build(service) {
        Some(other) => Err(other.attach_error()),
        None => Ok(()),
    }
}

/// Where this process's tmux would put the service's socket for `-L` (`label`), as tmux (from 3.2)
/// finds it: in `TMUX_TMPDIR` when its real path can be had, else in /tmp's, without a word; then
/// `tmux-UID/` and the name. taskman names it by this path (`-S`) on every call, so `tmux -L`
/// by hand finds it. /tmp is `TASKMAN_TEST_TMUX_TMP` in tests, which mustn't look in the
/// developer's own.
fn socket_here() -> PathBuf {
    let tmp =
        test_var("TASKMAN_TEST_TMUX_TMP").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    let dir = std::env::var_os("TMUX_TMPDIR").filter(|d| !d.is_empty());
    let dir = dir
        .and_then(|d| std::fs::canonicalize(d).ok())
        .unwrap_or_else(|| std::fs::canonicalize(&tmp).unwrap_or(tmp));
    // SAFETY: getuid reads no memory and can't fail.
    dir.join(format!("tmux-{}", unsafe { libc::getuid() })).join(label())
}

/// Stops a tmux server on the service's socket, whatever its sessions (one a tmux.conf made a
/// session in, say), and waits up to 2 seconds for it to stop taking connections: what a
/// supervisor killed outside a manager left, or one from before an update, whose server ran as a
/// daemon. Whether there was one.
fn stop_leftover() -> bool {
    if tmux_out(&["list-sessions"]).is_none() {
        return false;
    }
    let _ = tmux_out(&["kill-server"]);
    let socket = SERVER_SOCKET.get().cloned().unwrap_or_else(socket_here);
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while listening(&socket) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Whether a server takes connections on the socket at `path`. A raw connection, not a tmux
/// client: one whose server has gone is refused.
fn listening(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// Whether the service's tmux session is there. Asks tmux only once that can't make this the
/// first client of a server the supervisor is starting: a new tmux server loads the tmux.conf as
/// its first client connects, and only that client's commands wait for it, so the supervisor's
/// start must be that client (`supervise_with`). The service's taskman runs in the pane that start
/// made, so once it holds the state the start has run; until then the session isn't there, yet.
pub fn session_there() -> bool {
    service_taskman_holds_the_state() && tmux_out(&["has-session", "-t", SESSION]).is_some()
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
    let process::Read::Got(env) = process::environment(pid) else { return None };
    let tmux = env.iter().find_map(|v| v.strip_prefix(b"TMUX="))?;
    let tmux = String::from_utf8_lossy(tmux);
    let socket = PathBuf::from(tmux.rsplitn(3, ',').nth(2)?);
    if socket.file_name().is_none_or(|n| n != label()) {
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
/// `log` says where to read why it failed.
fn wait_for_session(service: &dyn Found, started: bool, log: &str) -> Result<(), String> {
    let start = std::time::Instant::now();
    let mut said = false;
    while !session_there() {
        stopped(&service.state()?, started, log)?;
        // Its taskman started, in a tmux this shell doesn't look in, or another build's.
        refuse_other_build(service)?;
        elsewhere()?;
        if start.elapsed() > attach_wait() {
            // tmux is asked for the session only once the service's taskman holds this shell's
            // state folder: an XDG_STATE_HOME the service's login shell doesn't share puts it
            // elsewhere, and attach waits until this. The running service keeps its folder until
            // it starts again.
            let zdotdir = std::env::var_os("ZDOTDIR").map(PathBuf::from);
            let file = User::me().map_or_else(
                |_| "your login file".to_string(),
                |u| crate::store::login_file(&service_shell(), &u.home, zdotdir.as_deref()),
            );
            return Err(format!(
                "the taskman service runs, but its tmux session isn't there: {log}. If \
                 XDG_STATE_HOME is set only in ~/.bashrc or ~/.zshrc, the service has a different \
                 state folder from this shell's: set it in {file} too. Then start the service \
                 afresh: {}",
                afresh(label())
            ));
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

/// The tmux server, run in the foreground (`tmux -D`) as the supervisor's own child, so it's held
/// by what holds the supervisor: the unit's cgroup under systemd, the job's process group under
/// launchd, which ends it with the job however the job ends. Its pid is the server's until the
/// supervisor reaps it, which only `status` and `signal` do, each holding the lock: a signal can't
/// reach a process that has its pid since, and no start time is needed to tell.
struct Server {
    pid: i32,
    child: std::sync::Mutex<std::process::Child>,
    /// Ends (disconnected) once all tmux wrote to its stderr has gone to the journal.
    all_read: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

/// Has what the tmux server wrote last reach the journal before the error the supervisor ends with,
/// as a failed start returns: once the server has ended, a wait of half a second at most for the
/// rest of its stderr, which ends as the server does.
struct Words(std::sync::Arc<Server>);

impl Drop for Words {
    fn drop(&mut self) {
        if self.0.ended() {
            let all_read =
                self.0.all_read.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = all_read.recv_timeout(Duration::from_millis(500));
        }
    }
}

impl Server {
    fn child(&self) -> std::sync::MutexGuard<'_, std::process::Child> {
        self.child.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// How it ended, once it has (std keeps the status once it's reaped). One that can't be
    /// waited on counts as ended, as nothing could signal it safely.
    fn status(&self) -> Option<Result<std::process::ExitStatus, ()>> {
        match self.child().try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(Ok(status)),
            Err(_) => Some(Err(())),
        }
    }

    fn ended(&self) -> bool {
        self.status().is_some()
    }

    /// Waits up to `limit` for it to end; whether it has.
    fn ends_within(&self, limit: Duration) -> bool {
        let until = std::time::Instant::now() + limit;
        while !self.ended() {
            if std::time::Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }

    /// Sends it `signal` while it runs; whether it was sent.
    fn signal(&self, signal: libc::c_int) -> bool {
        let mut child = self.child();
        // SAFETY: kill sends a signal and touches no memory. Not reaped (checked under the same
        // lock, and nothing else waits on it), so the pid is still the server's.
        matches!(child.try_wait(), Ok(None)) && unsafe { libc::kill(self.pid, signal) } == 0
    }
}

/// How the tmux server ended, for the journal.
fn ended_how(status: Result<std::process::ExitStatus, ()>) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status {
        Ok(s) if s.success() => "tmux's server ended".into(),
        Ok(s) => match (s.code(), s.signal()) {
            (Some(code), _) => format!("tmux's server exited with {code}"),
            (None, Some(signal)) => format!("tmux's server was killed by signal {signal}"),
            (None, None) => format!("tmux's server ended: {s}"),
        },
        Err(()) => "tmux's server can't be waited on".into(),
    }
}

/// A process the supervisor waits on, which isn't its child: taskman, the pane's. Its start time
/// tells it from a process that has its pid later.
struct Watched {
    pid: i32,
    /// What it was when the supervisor first looked.
    first: process::Read<process::Started>,
    /// On Linux, the process itself (a pidfd), which a signal reaches whatever has its pid since.
    #[cfg(target_os = "linux")]
    fd: Option<std::os::fd::OwnedFd>,
}

impl Watched {
    fn new(pid: i32) -> Self {
        let first = process::started(pid);
        #[cfg(target_os = "linux")]
        {
            // Taken after the first look and checked against it, so it's the process looked at.
            let fd = pidfd::open(pid).filter(|_| still_it(&first, &process::started(pid)));
            Self { pid, first, fd }
        }
        #[cfg(not(target_os = "linux"))]
        Self { pid, first }
    }

    fn ended(&self) -> bool {
        has_ended(&self.first, &process::started(self.pid))
    }

    /// Whether the pid is still this process, by its start time.
    fn still_it(&self) -> bool {
        still_it(&self.first, &process::started(self.pid))
    }

    /// Sends it `signal`; whether it was sent. On Linux through its pidfd, which reaches only
    /// it; elsewhere by its pid, only while its start time shows it's still this process
    /// (`still_it`), checked just before.
    fn signal(&self, signal: libc::c_int) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(fd) = &self.fd {
            return pidfd::signal(fd, signal);
        }
        // SAFETY: kill sends a signal and touches no memory; the pid is above 0 (checked as read).
        self.still_it() && unsafe { libc::kill(self.pid, signal) } == 0
    }
}

/// pidfds: a process itself, rather than a pid another process may have since.
#[cfg(target_os = "linux")]
mod pidfd {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    pub fn open(pid: i32) -> Option<OwnedFd> {
        // SAFETY: pidfd_open takes a pid and flags, reads no memory, and returns a new descriptor
        // or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
        let fd = i32::try_from(fd).ok().filter(|fd| *fd >= 0)?;
        // SAFETY: a descriptor pidfd_open just made, owned by nothing else.
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub fn signal(fd: &OwnedFd, signal: libc::c_int) -> bool {
        let info = std::ptr::null::<libc::siginfo_t>();
        // SAFETY: pidfd_send_signal reads the descriptor; `info` is null, so it reads no memory.
        unsafe {
            libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, info, 0u32) == 0
        }
    }
}

/// Whether a process the supervisor watches is surely still the one it first saw, from what it
/// was then (`first`) and what it is now (`now`): only when both were read and it started at
/// the same time. Not `!has_ended`, which takes one that can't be read for one that runs on:
/// signalled, that could be another process of the user's that has its pid since.
fn still_it(
    first: &process::Read<process::Started>,
    now: &process::Read<process::Started>,
) -> bool {
    matches!((first, now), (process::Read::Got(a), process::Read::Got(b)) if a == b)
}

/// Whether a process the supervisor watches has ended, from what it was when first seen (`first`)
/// and what it is now (`now`): gone (a zombie tmux hasn't reaped yet included), another user's,
/// or a process that started at another time, which has its pid now. One that can't be read, now
/// or when it was first seen, hasn't ended while its pid is there: the supervisor would otherwise
/// take a taskman that runs on for one that ended.
fn has_ended(
    first: &process::Read<process::Started>,
    now: &process::Read<process::Started>,
) -> bool {
    use process::Read::{Foreign, Gone, Got, Unknown};
    match (first, now) {
        (Gone | Foreign, _) | (_, Gone | Foreign) => true,
        (Got(first), Got(now)) => first != now,
        (Unknown, _) | (_, Unknown) => false,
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
    /// ending counts as a failure, and the service manager starts it again.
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
    /// Whether a stop explains it: not a quit, or a failure that came as it was stopped.
    fn by_the_stop(&self) -> bool {
        matches!(self, Ending::Unsaid | Ending::ServerGone | Ending::Crashed)
    }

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

    /// Why the service is stopped after this ending, for the supervisor's record (`Stop::keep`).
    fn stop(&self) -> Stop {
        match self {
            Ending::Quit => Stop::Quit,
            Ending::Held => Stop::Held,
            other => Stop::Failed(other.says().unwrap_or_default()),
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
    /// A signal asking it to stop (the manager stopping the service, the machine shutting down),
    /// and when it came: the stop is bounded from then.
    Stop(std::time::Instant),
    /// taskman ended.
    Ended,
}

/// The PATH the supervisor finds tmux on (`merged_path`): its own may be launchd's bare one, or a
/// login shell's that lacks the folder tmux is in (Homebrew's, set up only in `~/.zshrc`, say).
static SUPERVISOR_PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The socket of the server the supervisor started, once it has: every later call names it, as
/// `socket_here` would take /tmp's should `TMUX_TMPDIR` be removed while the service runs, and a
/// `kill-server` there would end someone else's tmux.
static SERVER_SOCKET: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// `tmux` with `args`, found on the supervisor's PATH in the supervisor, on the service's server
/// by its socket's path (`-S`): the one the supervisor started (`SERVER_SOCKET`), else
/// `socket_here`.
fn tmux(args: &[&str]) -> Command {
    match SERVER_SOCKET.get() {
        Some(socket) => tmux_on(socket, args),
        None => tmux_on(&socket_here(), args),
    }
}

/// `tmux` for the server on `socket`.
fn tmux_on(socket: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("tmux");
    if let Some(path) = SUPERVISOR_PATH.get() {
        // A PATH set on the command is where the command is looked for too.
        cmd.env("PATH", path);
    }
    cmd.arg("-S").arg(socket).args(args);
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
///
/// A holder whose words can't be read counts as the service's: then the supervisor waits for it
/// to let the state go rather than start a taskman that would only stop, held, and attach and
/// install start the service rather than refuse.
pub fn service_taskman_holds_the_state() -> bool {
    crate::store::locked() && lock_holder().is_some_and(|pid| the_services(&process::args(pid)))
}

/// Whether a process whose words are `args` is the service's taskman. Never another user's, as
/// the service runs as this one; one of this user's that can't be read is (see
/// `service_taskman_holds_the_state`).
fn the_services(args: &process::Read<process::Words>) -> bool {
    match args {
        process::Read::Got(args) => args.iter().any(|arg| arg == PANE_FLAG.as_bytes()),
        process::Read::Gone | process::Read::Foreign => false,
        process::Read::Unknown => true,
    }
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
fn keep_the_socket(server: std::sync::Arc<Server>, socket: PathBuf) {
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
            let says = if !ours_alone(folder) {
                format!(
                    "tmux's socket was removed, and its folder {} isn't yours alone: remove the \
                     folder for it to be made again",
                    folder.display()
                )
            } else if server.signal(libc::SIGUSR1) {
                "tmux's socket was removed: making it again".to_string()
            } else {
                break;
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
    let manager = manager();
    let limited = manager.limits_starts();
    // Run by launchd, which starts taskman itself, so that macOS names taskman (in Login Items, and
    // when it asks about files): it goes on through the login shell, counted (below) first.
    let (login, args) = match args {
        [flag, shell, rest @ ..] if flag == LOGIN_FLAG => (Some(shell.as_str()), rest),
        _ => (None, args),
    };
    // Before anything can fail: what's kept is about an earlier start.
    if manager.run_id().is_some() {
        StoppedRun::forget();
    }
    let counted = args.first().is_some_and(|a| a == COUNTED_FLAG);
    let args = if counted { &args[1..] } else { args };
    let recorded = args.windows(2).find(|w| w[0] == "--path").map_or("", |w| w[1].as_str());
    let _ = SUPERVISOR_PATH.set(merged_path(recorded, &std::env::var("PATH").unwrap_or_default()));
    // First, where the manager has no start limit of its own: a failure that comes on every start
    // (an option an update changed, say) is counted too. Nothing runs yet, so a stop meanwhile
    // loses nothing.
    if limited
        && !counted
        && let Err(why) = count_start(crate::util::now())
    {
        eprintln!("taskman service: {why}; taskman attach starts it again");
        let _ = Stop::GaveUp(why).keep();
        return 0;
    }
    if let Some(shell) = login {
        let e = through_login_shell(shell, args);
        eprintln!("taskman service: {}", crate::untrusted::clean(&e));
        if limited {
            let _ = Stop::Failed(e).keep();
        }
        return 1;
    }
    match supervise_with(manager.as_ref(), limited, args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("taskman service: {}", crate::untrusted::clean(&e));
            // Started again, within the limit: what status says meanwhile.
            if limited {
                let _ = Stop::Failed(e).keep();
            }
            1
        }
    }
}

/// The supervisor's first options where launchd runs it: the login shell to go on through.
pub const LOGIN_FLAG: &str = "--login-shell";

/// The option the supervisor goes on through the login shell with: its start is counted already.
const COUNTED_FLAG: &str = "--counted";

/// Runs `taskman service run` with `args` again through `shell` as a login shell, so the service
/// gets the user's environment; returns only why that failed.
fn through_login_shell(shell: &str, args: &[String]) -> String {
    use std::os::unix::process::CommandExt;
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => return format!("couldn't tell where taskman is: {e}"),
    };
    let Some(exe) = exe.to_str() else { return "taskman's path isn't text".into() };
    let e = Command::new(shell).args(["-l", "-c", &login_command(exe, args)]).exec();
    format!("couldn't run the login shell {shell}: {e}")
}

/// What the login shell runs: taskman at `exe`, its start counted, with `args`.
fn login_command(exe: &str, args: &[String]) -> String {
    let mut run = format!("exec {} service run {COUNTED_FLAG}", sh_quote(exe));
    for arg in args {
        run.push(' ');
        run.push_str(&sh_quote(arg));
    }
    run
}

/// Counts a start at `now` (`Starts`), or says why not: too many lately, or a count that can't be
/// kept, which could never stop a loop. Why the service stopped before is forgotten, but for a
/// failure: attach, which saw the session end, may read it after launchd has started it again.
fn count_start(now: i64) -> Result<(), String> {
    let text = std::fs::read_to_string(Starts::file()).unwrap_or_default();
    let starts = Starts::read(&text, now).start(now)?;
    starts.keep().map_err(|e| {
        format!("it couldn't count its starts ({e}), so taskman stopped starting it")
    })?;
    if !matches!(Stop::kept(), Some(Stop::Failed(_))) {
        let _ = std::fs::remove_file(Stop::file());
    }
    Ok(())
}

/// The supervisor, once its start is counted. `limited`: the manager has no start limit, so the
/// supervisor keeps a record of why the service stopped (`Stop::keep`).
fn supervise_with(manager: &dyn Manager, limited: bool, args: &[String]) -> Result<i32, String> {
    let usage = usage(manager);
    let stopped_early = || {
        if limited {
            let _ = Stop::Quit.keep();
        }
        StoppedRun::keep(manager);
        Ok(0)
    };
    let mut recorded = None;
    let mut lex = Lexer::new(args, &usage);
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
            let _ = stops.send(Heard::Stop(std::time::Instant::now()));
        }
    });

    let exe =
        std::env::current_exe().map_err(|e| format!("couldn't tell where taskman is: {e}"))?;
    let exe = exe.to_str().ok_or("taskman's path isn't text")?.to_string();
    let login = std::env::var("PATH").unwrap_or_default();
    let path = merged_path(recorded.as_deref().unwrap_or(""), &login);

    // What a supervisor that was killed left: its tmux server, or its taskman still quitting after
    // systemd killed the server. Either would hold the state folder.
    let leftover = stop_leftover();
    if leftover {
        eprintln!(
            "taskman service: a tmux server from before (the service was killed) was still \
             running: stopped it"
        );
    }
    // Every call names the server by this path, its start included: what tmux prints of it may
    // not be the path (it writes some characters as escapes, or `_` without a UTF-8 locale), and
    // `tmux -L` by hand finds it there, as tmux reckons the same. `-S` doesn't make the folder,
    // which `-L` does: made here as tmux makes it, and refused as tmux refuses it.
    let socket = socket_here();
    let folder = socket.parent().ok_or("tmux's socket has no folder")?;
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder);
    }
    tmux_would_use(folder)?;
    let _ = SERVER_SOCKET.set(socket.clone());
    if leftover || service_taskman_holds_the_state() {
        let until = std::time::Instant::now() + Duration::from_secs(40);
        while crate::store::locked() && std::time::Instant::now() < until {
            if let Ok(Heard::Stop(_)) = rx.recv_timeout(Duration::from_millis(200)) {
                return stopped_early();
            }
        }
    }
    // A stop that came meanwhile: no taskman to start only to stop it again.
    if let Ok(Heard::Stop(_)) = rx.try_recv() {
        return stopped_early();
    }
    let _ = Said::take();

    // `tmux -D` would join a server still on the socket as a client, and the session's start
    // would run there. A raw connection can't be a new server's first client: none is starting.
    if listening(&socket) {
        let at = crate::resume::quote(&socket.display().to_string());
        return Err(format!(
            "something on {at}, the service's socket, takes connections and didn't stop, and \
             the service's tmux would join it: end the process listening there, or stop it with: \
             tmux -S {at} kill-server"
        ));
    }
    let server = std::sync::Arc::new(start_server(&path)?);
    // Its last words in the journal before the supervisor's, however this ends.
    let _words = Words(server.clone());
    // The pane's user bus: the server's own can't be reached (`NO_BUS`).
    let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    // Off before the session, whatever the user's tmux.conf says: on, the detached session, or the
    // server, would end at once. The server is the service's own, so nothing of the user's changes.
    // `-N`: never a server of this client's own, should it come before the server listens.
    let mut set_bus = vec![
        "-N",
        // What it prints in UTF-8, whatever the locale: the pids, at least, are read as written.
        "-u",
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
        "set-option",
        "-g",
        COLOURS_SLOT,
        COLOURS_AS_SENT,
        ";",
        // On, so taskman's pane gets the focus as a terminal attaches, on tmux 3.2 (3.3 and later
        // give it regardless), which is how taskman knows one has (`App::focus_gained`): to ask
        // its colours again, and to say how to detach. On any tmux it passes on the terminal's own
        // focus changes too, which notifications go by.
        "set-option",
        "-s",
        "focus-events",
        "on",
        ";",
        "set-environment",
        "-g",
    ];
    match &bus {
        Some(address) => set_bus.extend(["DBUS_SESSION_BUS_ADDRESS", address.as_str()]),
        None => set_bus.extend(["-u", "DBUS_SESSION_BUS_ADDRESS"]),
    }
    set_bus.push(";");
    // Made anew for each try: `proc::run` adds to the command it's given.
    let start = || {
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
            STARTED_FORMAT,
            "--",
            &exe,
            PANE_FLAG,
            ";",
            // In the same command sequence as the session, so it applies before taskman can end:
            // the session stays after taskman, so a server that's gone tells its end from
            // taskman's own.
            "set-option",
            "-w",
            "-t",
            SESSION,
            "remain-on-exit",
            "on",
        ]);
        // As the server's: the session takes some of its environment from this client
        // (`update-environment`).
        server_env(&mut start, &path);
        start
    };
    // The server loads the tmux.conf as its first client connects, and only that client's commands
    // wait for it: so this is the first, and it's tried again until the server listens.
    let until = std::time::Instant::now() + listen_wait();
    let out = loop {
        // Ended (it found a server on the socket after all, say): the start would reach another.
        if let Some(status) = server.status() {
            return Err(format!("{} as it started", ended_how(status)));
        }
        let out = proc::run(&mut start(), CALL).map_err(|e| format!("couldn't run tmux: {e}"));
        let out = match out {
            Ok(out) => out,
            Err(e) => {
                end_server(&server);
                return Err(e);
            }
        };
        if out.status.success() || !not_listening_yet(&out.stderr) {
            break out;
        }
        // tmux 3.2 goes on running without a word when it can't make its socket.
        if std::time::Instant::now() > until {
            end_server(&server);
            let at = crate::resume::quote(&socket.display().to_string());
            return Err(format!("tmux's server never listened on {at}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let Some((pid, started_on)) = started(&out.stdout) else {
        // A server failing as its client did (`error connecting`) ends by itself in a moment,
        // saying why; under load the client can fail first, and a signal before tmux has set up
        // its handlers would end it unheard.
        server.ends_within(Duration::from_millis(500));
        // The server ending part-way (`lost server`, say): how, too.
        let ended = server.status().map(|s| format!(" ({})", ended_how(s))).unwrap_or_default();
        end_server(&server);
        return Err(format!("{}{ended}", didnt_start(&out.stdout, &out.stderr)));
    };
    // A server another started on the socket since the check above: the session started there
    // goes, so no taskman runs on unsupervised. (The options the start set there stay.)
    if started_on != server.pid {
        let _ = tmux_out(&["kill-session", "-t", &format!("={SESSION}")]);
        end_server(&server);
        return Err(format!(
            "taskman started in another tmux server (pid {started_on}) on the service's socket, \
             not the service's"
        ));
    }
    // A pid of 0 or less would name a group of processes to the signals sent to it.
    if pid <= 0 {
        end_server(&server);
        return Err(format!("tmux gave a pid that names no process: {pid}"));
    }
    let taskman = Watched::new(pid);
    // Its own, for the signals: `taskman` goes to the thread that watches it.
    let asked = Watched::new(pid);
    keep_the_socket(server.clone(), socket);
    let ended = tx;
    std::thread::spawn(move || {
        while !taskman.ended() {
            std::thread::sleep(WATCH);
        }
        let _ = ended.send(Heard::Ended);
    });

    // A stop is bounded, so the supervisor always stops the server itself before the manager kills
    // it (45s), and says so: what a kill leaves is ended too (the unit's cgroup, the job's process
    // group), but without a word in the journal, and without the record a forced stop writes on
    // macOS. taskman's second SIGTERM has it stop waiting for git.
    let (again, limit) = stop_bounds();
    let mut stopping: Option<std::time::Instant> = None;
    let mut asked_again = false;
    let mut cut_off = false;
    loop {
        let heard = match stopping {
            None => rx.recv().ok(),
            Some(at) => {
                let next = at + if asked_again { limit } else { again };
                match rx.recv_timeout(next.saturating_duration_since(std::time::Instant::now())) {
                    Ok(heard) => Some(heard),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !asked_again => {
                        asked_again = true;
                        eprintln!(
                            "taskman service: taskman is still quitting after {}s: asking it again",
                            again.as_secs()
                        );
                        asked.signal(libc::SIGTERM);
                        continue;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        eprintln!(
                            "taskman service: taskman didn't quit in {}s: stopping its tmux server",
                            limit.as_secs()
                        );
                        cut_off = true;
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
                }
            }
        };
        match heard {
            Some(Heard::Stop(at)) => {
                // A second signal is a second SIGTERM for taskman too.
                stopping.get_or_insert(at);
                asked.signal(libc::SIGTERM);
            }
            Some(Heard::Ended) | None => break,
        }
    }
    let stopping = stopping.is_some();
    // Cut off, the record and then the server first: the manager's 45s may be nearly up, and an
    // attached client reads the record as the server ends. The record waits a second at most: a
    // state folder that hangs may be why taskman didn't quit, and the server must end regardless.
    if cut_off {
        if limited {
            let (done, wrote) = std::sync::mpsc::channel();
            let writing = std::thread::Builder::new().spawn(move || {
                let _ = Stop::Forced.keep();
                let _ = done.send(());
            });
            match writing {
                Ok(_) => {
                    let _ = wrote.recv_timeout(Duration::from_secs(1));
                }
                // No thread to be had: written here, unbounded, rather than not at all.
                Err(_) => {
                    let _ = Stop::Forced.keep();
                }
            }
        }
        end_server(&server);
    }
    // The lock file names who took the lock. A lock still held in this taskman's name is a process
    // it forked a moment before it was killed, which holds it until it runs its program.
    let holder = lock_holder();
    let held = crate::store::locked() && holder != Some(pid);
    // From the server itself, not by asking tmux: a socket removed meanwhile would make it look
    // gone.
    let server_status = server.status();
    let server_gone = cut_off || server_status.is_some();
    if !cut_off && let Some(status) = server_status {
        eprintln!("taskman service: {}", ended_how(status));
    }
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
    let status = manager.exit_status(&end);
    if limited && !cut_off {
        // A stop is taskman's quit, as the supervisor had it quit.
        let _ = if stopping { Stop::Quit } else { end.stop() }.keep();
    }
    // Before the server ends below, and an attached client with it, whose attach reads this.
    if stopping && !cut_off && end.by_the_stop() {
        StoppedRun::keep(manager);
    }
    if !cut_off {
        // A server its socket no longer reaches (removed less than `SOCKET_WATCH` before, or in a
        // folder that isn't the user's alone, so not made again): ended by a signal, as a forced
        // stop does; given a moment to end first when the kill-server reached it.
        // Bounded: the server may be what's stuck, and it's signalled next anyway.
        let killed = proc::run(&mut tmux(&["kill-server"]), Duration::from_secs(5));
        if killed.is_ok_and(|o| o.status.success()) {
            server.ends_within(Duration::from_secs(1));
        }
        end_server(&server);
    }
    Ok(if stopping { 0 } else { status })
}

/// What the session's start has tmux print: a marker, taskman's pid and the server's. The marker
/// tells the line from what a hook in the user's tmux.conf prints, before it (`after-set-option`)
/// or after it (`after-new-session`).
const STARTED_FORMAT: &str = "taskman-started #{pane_pid} #{pid}";

/// What `new-session -P -F STARTED_FORMAT` printed, from the first line that has the marker:
/// taskman's pid and the server's.
fn started(said: &[u8]) -> Option<(i32, i32)> {
    let line = said.split(|&b| b == b'\n').find_map(|l| l.strip_prefix(b"taskman-started "))?;
    let line = std::str::from_utf8(line).ok()?.trim_end();
    let (pid, server) = line.split_once(' ')?;
    Some((pid.parse().ok()?, server.parse().ok()?))
}

/// Fails, saying why, unless tmux would use `folder` for its socket: a folder (not a link) of this
/// user's that others outside its group can't use, which is what tmux asks of one before it
/// listens there with `-L`.
fn tmux_would_use(folder: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let at = || crate::resume::quote(&folder.display().to_string());
    let meta = folder
        .symlink_metadata()
        .map_err(|e| format!("couldn't make tmux's socket folder {}: {e}", at()))?;
    // SAFETY: getuid reads no memory and can't fail.
    let me = unsafe { libc::getuid() };
    if !meta.is_dir() || meta.uid() != me || meta.mode() & 0o007 != 0 {
        return Err(format!(
            "tmux's socket folder {} isn't a folder of yours that others can't use, which tmux \
             needs: remove it, or give the service a folder of its own with TMUX_TMPDIR in your \
             profile",
            at()
        ));
    }
    Ok(())
}

/// What the supervisor says when tmux printed no line it can read as the session's start: what
/// tmux said, and the start of what it printed, the parts that are there.
fn didnt_start(printed: &[u8], err: &[u8]) -> String {
    let cut = |text: &[u8]| {
        let text = String::from_utf8_lossy(text);
        let text = text.trim();
        let cut: String = text.chars().take(200).collect();
        let more = if cut.len() < text.len() { "…" } else { "" };
        format!("{cut}{more}")
    };
    let mut says = "tmux didn't start taskman".to_string();
    let err = cut(err);
    if !err.is_empty() {
        says += &format!(": {err}");
    }
    let printed = cut(printed);
    if !printed.is_empty() {
        says += &format!(" (it printed {printed:?})");
    }
    says
}

/// Ends the tmux `server` without asking tmux: SIGTERM, on which it hangs up its panes and exits,
/// then SIGKILL a second later if it hasn't, and a wait for it.
fn end_server(server: &Server) {
    if server.signal(libc::SIGTERM) && !server.ends_within(Duration::from_secs(1)) {
        server.signal(libc::SIGKILL);
        server.ends_within(Duration::from_secs(1));
    }
}

/// Starts the service's tmux server in the foreground (`tmux -D`), as the supervisor's child, on
/// `SERVER_SOCKET`, with the panes' PATH (`path`). It takes no commands: the session is started by
/// a client after it. What it writes to its stderr (that it couldn't make its socket, from tmux
/// 3.3; a crash) goes to the journal, a line at a time: a pipe of the supervisor's own, so it
/// holds none the supervisor's caller reads to its end.
fn start_server(path: &str) -> Result<Server, String> {
    let mut cmd = tmux(&["-D"]);
    server_env(&mut cmd, path);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("couldn't run tmux: {e}"))?;
    // The thread drops `read` at the end of tmux's stderr, which `Words` waits for.
    let (read, all_read) = std::sync::mpsc::channel::<()>();
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(err).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                eprintln!("taskman service: tmux: {}", crate::untrusted::clean(line.trim_end()));
            }
            drop(read);
        });
    }
    let pid = i32::try_from(child.id()).map_err(|_| "tmux's pid is out of range".to_string())?;
    Ok(Server {
        pid,
        child: std::sync::Mutex::new(child),
        all_read: std::sync::Mutex::new(all_read),
    })
}

/// The environment of the service's tmux server, which is every pane's: the manager's variables
/// removed, the panes' PATH, a user bus that can't be reached (`NO_BUS`), and the supervisor's pid.
fn server_env(cmd: &mut Command, path: &str) {
    for var in MANAGER_ENV {
        cmd.env_remove(var);
    }
    cmd.env("PATH", path)
        .env("DBUS_SESSION_BUS_ADDRESS", NO_BUS)
        // Read only where the manager has no other way to tell (launchd), but set everywhere: one
        // way to start the server.
        .env(SERVICE_VAR, std::process::id().to_string());
}

/// Whether what a tmux client wrote to its stderr says only that no server listens on the socket
/// yet: refused, or the socket not there yet. Any line, as a wrapper may print before tmux. tmux
/// sets only `LC_CTYPE` and `LC_TIME` from the locale, so `strerror` speaks English. Anything
/// else (a socket path too long, a folder it can't reach) won't change on a second try.
fn not_listening_yet(err: &[u8]) -> bool {
    err.split(|&b| b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).any(|l| {
        l.starts_with(b"no server running on ")
            || l.starts_with(b"error connecting to ")
                && (l.ends_with(b"(No such file or directory)")
                    || l.ends_with(b"(Connection refused)"))
    })
}

/// How long the supervisor waits for its tmux server to listen: tmux 3.2 goes on running without
/// a word when it can't make its socket. `TASKMAN_TEST_LISTEN_MS` sets it.
fn listen_wait() -> Duration {
    let ms = test_var("TASKMAN_TEST_LISTEN_MS").and_then(|v| v.to_str()?.parse().ok());
    ms.map_or(CALL, Duration::from_millis)
}

/// How long the supervisor gives taskman to quit on a stop before it stops its tmux server.
const STOP_LIMIT_SECS: u64 = 40;

/// How long the supervisor waits for taskman to quit on a stop before it asks again, and before
/// it stops the tmux server: within the 45s the managers give it (`TimeoutStopSec`,
/// `ExitTimeOut`). `TASKMAN_TEST_STOP_MS` sets the second, the first three quarters of it.
fn stop_bounds() -> (Duration, Duration) {
    let ms = test_var("TASKMAN_TEST_STOP_MS").and_then(|v| v.to_str()?.parse().ok());
    let limit = ms.map_or(Duration::from_secs(STOP_LIMIT_SECS), Duration::from_millis);
    (limit * 3 / 4, limit)
}

/// The supervisor's own count of its starts, where the manager doesn't limit them
/// (`Manager::limits_starts`): their times in unix seconds, those in the last `START_MINUTES`.
#[derive(Debug, PartialEq, Eq)]
pub struct Starts(Vec<i64>);

impl Starts {
    /// The file the starts are kept in, in the state folder.
    fn file() -> PathBuf {
        crate::store::state_dir().join("service-starts")
    }

    /// The starts in `text` (a time on each line) that are in the last `START_MINUTES` at `now`.
    /// Not those after `now`, from a clock that was ahead: they'd stop the service starting until
    /// the clock caught up with them.
    pub fn read(text: &str, now: i64) -> Self {
        let window = i64::from(START_MINUTES) * 60;
        let near = |&t: &i64| t > now - window && t <= now;
        Self(text.lines().filter_map(|l| l.trim().parse().ok()).filter(near).collect())
    }

    /// With a start at `now`, or why not: too many in the last `START_MINUTES`.
    pub fn start(mut self, now: i64) -> Result<Self, String> {
        if self.0.len() >= START_BURST as usize {
            return Err(format!(
                "it was started {START_BURST} times in {START_MINUTES} minutes, so taskman \
                 stopped starting it"
            ));
        }
        self.0.push(now);
        Ok(self)
    }

    fn text(&self) -> String {
        self.0.iter().map(|t| format!("{t}\n")).collect()
    }

    /// When the supervisor last started, as its count has it.
    fn last() -> Option<i64> {
        let text = std::fs::read_to_string(Self::file()).ok()?;
        text.lines().filter_map(|l| l.trim().parse().ok()).max()
    }

    fn keep(&self) -> Result<(), String> {
        crate::store::write_atomic(&Self::file(), self.text().as_bytes()).map_err(|e| e.to_string())
    }

    /// Forgets the starts and why the service stopped, as for a start by hand: `taskman attach`
    /// starting the service again after it gave up.
    pub fn reset() {
        let _ = std::fs::remove_file(Self::file());
        let _ = std::fs::remove_file(Stop::file());
    }
}

/// The supervisor's record that a stop ended the service, kept under the start it ended
/// (`Manager::run_id`): a quit and a stop both exit with 0, and attach starts the service again
/// only after a stop. Anything else (no record, one of another start) counts as no stop.
struct StoppedRun;

impl StoppedRun {
    fn file() -> PathBuf {
        crate::store::state_dir().join("service-stopped-run")
    }

    /// Records that a stop ended this start of the service. Unwritten, attach leaves it stopped.
    fn keep(manager: &dyn Manager) {
        if let Some(run) = manager.run_id() {
            let _ = crate::store::write_atomic(&Self::file(), format!("{run}\n").as_bytes());
        }
    }

    fn forget() {
        let _ = std::fs::remove_file(Self::file());
    }

    /// Whether the record is of `run`.
    fn is(run: &str) -> bool {
        !run.is_empty() && std::fs::read_to_string(Self::file()).is_ok_and(|t| t.trim() == run)
    }
}

/// The supervisor's record of why the service stopped, where the manager can't say
/// (`Manager::limits_starts`), for `taskman service status`: one line for the kind, then why.
impl Stop {
    fn file() -> PathBuf {
        crate::store::state_dir().join("service-stopped")
    }

    fn text(&self) -> String {
        match self {
            Stop::Quit => "quit\n".into(),
            Stop::Held => "held\n".into(),
            Stop::Forced => "forced\n".into(),
            Stop::GaveUp(why) => format!("gave-up\n{why}\n"),
            Stop::Failed(why) => format!("failed\n{why}\n"),
        }
    }

    /// What's in a record. Why it failed may hold what taskman read from elsewhere (a tracker's
    /// error, say), so it's cleaned and put on one line, as status prints it in one.
    pub fn parse(text: &str) -> Option<Stop> {
        let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
        let rest = crate::untrusted::clean(rest.trim_end())
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        match first {
            "quit" => Some(Stop::Quit),
            "held" => Some(Stop::Held),
            "forced" => Some(Stop::Forced),
            "gave-up" => Some(Stop::GaveUp(rest)),
            "failed" => Some(Stop::Failed(rest)),
            _ => None,
        }
    }

    /// Unwritten, status can't say why.
    fn keep(&self) -> Result<(), String> {
        crate::store::write_atomic(&Self::file(), self.text().as_bytes()).map_err(|e| e.to_string())
    }

    /// The last record the supervisor kept.
    fn kept() -> Option<Stop> {
        Self::parse(&std::fs::read_to_string(Self::file()).ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn reads_the_shell_install_recorded() {
        let unit =
            "[Service]\nType=simple\nExecStart=/usr/bin/zsh -l -c \"exec taskman service run\"\n";
        assert_eq!(recorded_shell(unit).as_deref(), Some("/usr/bin/zsh"));
        let plist = "\t<array>\n\t\t<string>/opt/homebrew/bin/taskman</string>\n\t\t<string>service\
                     </string>\n\t\t<string>run</string>\n\t\t<string>--login-shell</string>\n\t\t\
                     <string>/bin/bash</string>\n\t</array>";
        assert_eq!(recorded_shell(plist).as_deref(), Some("/bin/bash"));
        assert_eq!(recorded_shell("ExecStart=taskman service run"), None, "not a path");
        assert_eq!(recorded_shell("ExecStart=/usr/bin/env bash -l -c x"), None, "not a shell");
        assert_eq!(recorded_shell("ExecStart=/usr/bin/fish -l -c x"), None, "never written");
        assert_eq!(recorded_shell("<string>--login-shell</string>"), None);
        assert_eq!(recorded_shell(""), None);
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
    fn reads_what_tmux_started() {
        assert_eq!(started(b"taskman-started 12 34\n"), Some((12, 34)));
        // Hooks' lines before it and after it.
        assert_eq!(started(b"set\n56 78\ntaskman-started 12 34\nmade\n"), Some((12, 34)));
        assert_eq!(started(b"taskman-started 12 34\r\n"), Some((12, 34)));
        assert_eq!(started(b"12 34\n"), None, "no marker");
        assert_eq!(started(b"taskman-started x 34\n"), None);
        assert_eq!(started(b"taskman-started 12\n"), None);
        assert_eq!(started(b""), None);
    }

    #[test]
    fn says_what_tmux_said_when_it_didnt_start() {
        assert_eq!(didnt_start(b"", b""), "tmux didn't start taskman");
        assert_eq!(didnt_start(b"", b"bad option\n"), "tmux didn't start taskman: bad option");
        assert_eq!(
            didnt_start(b"hook said\n", b""),
            "tmux didn't start taskman (it printed \"hook said\")"
        );
        let long = didnt_start("é".repeat(300).as_bytes(), b"");
        assert!(long.ends_with("…\")") && long.matches('é').count() == 200, "{long}");
        let long = didnt_start(b"", "é".repeat(300).as_bytes());
        assert!(long.ends_with('…') && long.matches('é').count() == 200, "{long}");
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
        assert_eq!(
            read(false, failed(), false, false).stop(),
            Stop::Failed("taskman couldn't start: couldn't read config.json".into())
        );
        assert!(matches!(read(false, failed(), true, true), Ending::Failed(_)));
        // Unsaid: a signal from elsewhere, the server gone, a kill or crash. All restart.
        assert_eq!(read(false, None, true, false), Ending::ServerGone);
        assert_eq!(read(false, None, false, true), Ending::Crashed);
        assert_eq!(read(false, None, false, false), Ending::Unsaid);
        let errored = read(false, Some(Said::Errored("broken pipe".into())), false, true);
        assert_eq!(errored.says().unwrap(), "taskman stopped with an error: broken pipe");
        assert_eq!(Ending::Quit.stop(), Stop::Quit);
        assert_eq!(Ending::Held.stop(), Stop::Held);
        assert!(matches!(errored.stop(), Stop::Failed(why) if why.contains("broken pipe")));
        assert_eq!(Ending::Quit.says(), None);
        assert_eq!(Ending::Held.says(), None);
        assert_eq!(
            read(false, failed(), false, false).says().unwrap(),
            "taskman couldn't start: couldn't read config.json"
        );
    }

    #[test]
    fn what_has_ended() {
        use process::Read::{Foreign, Gone, Got, Unknown};
        let at = |t: &str| Got(process::Started::at(t));
        assert!(!has_ended(&at("1"), &at("1")));
        // Its pid used again: another process now.
        assert!(has_ended(&at("1"), &at("2")));
        assert!(has_ended(&at("1"), &Gone));
        assert!(has_ended(&at("1"), &Foreign));
        // Gone or another user's when first seen: it had ended before the supervisor looked.
        assert!(has_ended(&Gone, &at("1")));
        assert!(has_ended(&Foreign, &Unknown));
        // Unreadable, then or now, with its pid there: it runs on, as far as anyone can tell.
        assert!(!has_ended(&Unknown, &at("1")));
        assert!(!has_ended(&at("1"), &Unknown));
        assert!(!has_ended(&Unknown, &Unknown));
    }

    #[test]
    fn only_a_process_surely_still_it_is_signalled() {
        use process::Read::{Foreign, Gone, Got, Unknown};
        let at = |t: &str| Got(process::Started::at(t));
        assert!(still_it(&at("1"), &at("1")));
        assert!(!still_it(&at("1"), &at("2")), "its pid used again");
        // Neither ended nor surely it: left alone.
        for (first, now) in [(at("1"), Unknown), (Unknown, at("1")), (Unknown, Unknown)] {
            assert!(!has_ended(&first, &now) && !still_it(&first, &now));
        }
        for gone in [Gone, Foreign] {
            assert!(!still_it(&at("1"), &gone) && !still_it(&gone, &at("1")));
        }
    }

    #[test]
    fn ends_its_own_server_and_signals_none_once_reaped() {
        /// Ends the child however the test ends, a failed assert included.
        struct Ended(Server);
        impl Drop for Ended {
            fn drop(&mut self) {
                self.0.signal(libc::SIGKILL);
                self.0.ends_within(Duration::from_secs(5));
            }
        }
        let child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        let all_read = std::sync::Mutex::new(std::sync::mpsc::channel().1);
        let server = Ended(Server { pid, child: std::sync::Mutex::new(child), all_read });
        let server = &server.0;
        assert!(!server.ended());
        end_server(server);
        assert!(server.ended());
        assert!(matches!(server.status(), Some(Ok(s)) if s.code().is_none()), "ended by a signal");
        // Reaped: its pid may be another process's now.
        assert!(!server.signal(0));
    }

    #[test]
    fn says_how_the_server_ended() {
        use std::os::unix::process::ExitStatusExt;
        let ended = |raw| ended_how(Ok(std::process::ExitStatus::from_raw(raw)));
        assert_eq!(ended(0), "tmux's server ended");
        assert_eq!(ended(1 << 8), "tmux's server exited with 1");
        assert_eq!(ended(libc::SIGKILL), "tmux's server was killed by signal 9");
        assert_eq!(ended_how(Err(())), "tmux's server can't be waited on");
    }

    #[test]
    fn tells_a_server_not_yet_listening() {
        assert!(not_listening_yet(b"no server running on /tmp/tmux-1000/taskman\n"));
        assert!(not_listening_yet(b"error connecting to /tmp/x (No such file or directory)\n"));
        assert!(not_listening_yet(b"error connecting to /tmp/x (Connection refused)\r\n"));
        // After a wrapper's own line.
        assert!(not_listening_yet(b"tmux wrapper here\nno server running on /tmp/x\n"));
        // What another try won't change.
        assert!(!not_listening_yet(b"error connecting to /tmp/x (File name too long)\n"));
        assert!(!not_listening_yet(b"error connecting to /tmp/x (Permission denied)\n"));
        assert!(!not_listening_yet(b"unknown option -- N\n"));
        assert!(!not_listening_yet(b"open terminal failed: not a terminal\n"));
        assert!(!not_listening_yet(b""));
    }

    #[test]
    fn whose_taskman_holds_the_state() {
        use process::Read::{Foreign, Gone, Got, Unknown};
        let words = |w: &[&str]| Got(w.iter().map(|w| w.as_bytes().to_vec()).collect());
        assert!(the_services(&words(&["/usr/local/bin/taskman", PANE_FLAG])));
        assert!(!the_services(&words(&["/usr/local/bin/taskman"])));
        assert!(!the_services(&words(&[])));
        assert!(!the_services(&Gone));
        // Another user's is never the service's, which runs as this one.
        assert!(!the_services(&Foreign));
        assert!(the_services(&Unknown));
    }

    #[test]
    fn goes_on_through_the_login_shell() {
        let args = ["--path".to_string(), "/x \"y\"/bin:/it's".to_string()];
        assert_eq!(
            login_command("/Users/a b/taskman", &args),
            "exec '/Users/a b/taskman' service run --counted --path '/x \"y\"/bin:/it'\\''s'"
        );
        assert_eq!(
            login_command("/usr/bin/taskman", &[]),
            "exec /usr/bin/taskman service run --counted"
        );
    }

    #[test]
    fn counts_starts() {
        let now = 1_000_000;
        let minute = 60;
        let text = format!(
            "{}\n{}\nnot a time\n{}\n{}\n",
            now - 11 * minute,
            now - 9 * minute,
            now + 5,
            now + 11 * minute
        );
        // Only the window's: not older, nor ahead of the clock.
        assert_eq!(Starts::read(&text, now), Starts(vec![now - 9 * minute]));
        let mut starts = Starts::read("", now);
        for i in 0..5 {
            starts = starts.start(now + i).unwrap();
        }
        assert_eq!(Starts::read(&starts.text(), now + 4).0.len(), 5);
        assert_eq!(
            starts.start(now + 5).unwrap_err(),
            "it was started 5 times in 10 minutes, so taskman stopped starting it"
        );
        // Ten minutes after the first, there's room again.
        let later = Starts::read(&Starts((0..5).map(|i| now + i).collect()).text(), now + 600);
        assert!(later.start(now + 600).is_ok());
    }

    #[test]
    fn keeps_why_it_stopped() {
        let stops = [
            Stop::Quit,
            Stop::Held,
            Stop::Forced,
            Stop::GaveUp("it was started 5 times in 10 minutes".into()),
            Stop::Failed("taskman crashed or was killed".into()),
        ];
        for stop in stops {
            assert_eq!(Stop::parse(&stop.text()), Some(stop));
        }
        assert_eq!(Stop::parse("stopping\n"), None);
        // Why it failed is what taskman said, which may hold another's text: one clean line.
        let Some(Stop::Failed(why)) = Stop::parse("failed\ncouldn't start:\n\x1b[2Jbad\tthing\n")
        else {
            panic!("not read as a failure")
        };
        assert!(why.starts_with("couldn't start: "), "{why}");
        assert!(!why.contains(['\n', '\t', '\x1b']), "{why}");
        assert_eq!(Stop::parse(""), None);
    }

    #[test]
    fn the_supervisors_record_goes_with_a_reset() {
        std::fs::create_dir_all(crate::store::state_dir()).unwrap();
        Starts(vec![1, 2]).keep().unwrap();
        Stop::Held.keep().unwrap();
        assert_eq!(Stop::kept(), Some(Stop::Held));
        Starts::reset();
        assert_eq!(Stop::kept(), None);
        assert!(!Starts::file().exists());
    }

    #[test]
    fn a_start_forgets_why_it_stopped_but_a_failure() {
        std::fs::create_dir_all(crate::store::state_dir()).unwrap();
        let now = 1_000_000;
        Stop::Quit.keep().unwrap();
        count_start(now).unwrap();
        assert_eq!(Stop::kept(), None);
        // Attach, which saw the session end, may look after launchd has started it again.
        Stop::Failed("it crashed".into()).keep().unwrap();
        count_start(now + 1).unwrap();
        assert_eq!(Stop::kept(), Some(Stop::Failed("it crashed".into())));
        assert_eq!(
            Starts::read(&std::fs::read_to_string(Starts::file()).unwrap(), now + 1).0.len(),
            2
        );
    }

    #[test]
    fn status_and_attach_read_a_state() {
        let log = "the log says why";
        let report = |state| report(&state, log);
        assert_eq!(report(State::NotInstalled).1, 4);
        assert_eq!(report(State::Running { for_secs: None, restarts: 0 }), ("running".into(), 0));
        assert_eq!(
            report(State::Stopped(Stop::GaveUp(
                "it was started 5 times in 10 minutes, so \
                taskman stopped starting it"
                    .into()
            )))
            .0,
            "stopped: it was started 5 times in 10 minutes, so taskman stopped starting it. the \
             log says why; taskman attach starts it again"
        );
        assert_eq!(report(State::Broken("can't load it".into())), ("can't load it".into(), 3));
        // Attach waits while it runs or starts, and says why it stopped otherwise.
        for coming in [
            State::Starting,
            State::Restarting(10),
            State::Running { for_secs: Some(5), restarts: 1 },
        ] {
            assert_eq!(stopped(&coming, true, log), Ok(()));
        }
        assert_eq!(
            stopped(&State::Stopped(Stop::Held), true, log).unwrap_err(),
            "the taskman service stopped as it started: stopped: another taskman was running on \
             the same state. Quit that one, then: taskman attach"
        );
        assert!(
            stopped(&State::Stopped(Stop::Failed("signal".into())), false, log)
                .unwrap_err()
                .starts_with("the taskman service stopped: it failed (signal)")
        );
        for ending in [State::Stopped(Stop::Quit), State::Stopping { failed: false }] {
            assert_eq!(stopped(&ending, false, log).unwrap_err(), ENDING);
        }
        // Removed or broken while attach waits: said as it is, not as a quit.
        assert_eq!(
            stopped(
                &State::Broken("systemd can't load the service (bad-setting)".into()),
                false,
                log
            )
            .unwrap_err(),
            "the taskman service systemd can't load the service (bad-setting)"
        );
        assert_eq!(
            stopped(&State::Stopping { failed: true }, false, log).unwrap_err(),
            "the taskman service stopping"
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
        assert_eq!(label(), "taskman-dev", "a development build names its own");
        assert!(inside_service("/tmp/tmux-1000/taskman-dev,4321,0", 1000));
        assert!(inside_service("/run/a,b/tmux-1000/taskman-dev,4321,0", 1000));
        // Another server, a release's, another user's, or no tmux at all.
        assert!(!inside_service("/tmp/tmux-1000/default,4321,0", 1000));
        assert!(!inside_service("/tmp/tmux-1000/taskman,4321,0", 1000));
        assert!(!inside_service("/tmp/tmux-1001/taskman-dev,4321,0", 1000));
        assert!(!inside_service("/tmp/tmux-1000/taskman-dev", 1000));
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
            let ours = format!("{folder}/tmux-{uid}/{},{pid},{session}", label());
            prop_assert!(inside_service(&ours, uid));
            let other = format!("{folder}/tmux-{uid}/{name},{pid},{session}");
            prop_assert_eq!(inside_service(&other, uid), name == label());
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
}
