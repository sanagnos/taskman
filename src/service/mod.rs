//! `taskman service`: taskman as a background service, in a tmux session on a socket of its own,
//! for the user to attach to over ssh (`taskman attach`). What differs between the service managers
//! that run it is behind `Manager`: `systemd` on Linux. This file holds what they share: the
//! commands' front, attach, and the supervisor the service runs, which starts taskman in tmux and
//! ends as it did.

use crate::cli::{Arg, Lexer, out};
use crate::{keys, proc};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

mod systemd;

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

/// How long a call to tmux or to the service manager may take.
const CALL: Duration = Duration::from_secs(20);

// ---- the commands ---------------------------------------------------------------------------

/// What differs between the service managers that run the service, each a type of its own:
/// `systemd::Systemd` on Linux. The rest (the supervisor, its tmux, attach) is shared.
trait Manager {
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
}

/// taskman's service as attach found it.
trait Found {
    /// Whether it ran when found.
    fn running(&self) -> bool;
    /// Starts it, one given up on included.
    fn start(&self) -> Result<(), String>;
    /// Fails, saying why, once the service has stopped, while attach waits for its tmux session.
    /// `started`: whether attach started it, rather than finding it running with no session.
    fn stopped(&self, started: bool) -> Result<(), String>;
    /// Whether the service, whose tmux just ended under `taskman attach`, ended other than by a
    /// quit or a stop.
    fn ended_unexpectedly(&self) -> bool;
    /// Where to read what went wrong: "journalctl --user -u taskman says why".
    fn log(&self) -> &'static str;
}

/// The manager that runs the service here.
fn manager() -> Box<dyn Manager> {
    Box::new(systemd::Systemd)
}

/// What attach says when the service isn't installed.
const NOT_INSTALLED: &str = "taskman doesn't run in the background here yet: taskman service install sets it up and starts \
     it";

/// What attach says when the service it found running stopped before its tmux session came.
const ENDING: &str = "taskman is ending (quit in another terminal, or stopped): run taskman attach \
     again in a moment to start it";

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
            Some("install") => manager().install(),
            Some("uninstall") => manager().uninstall(),
            Some("status") => manager().status(),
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
    /// The file that sets it up: the unit file.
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
             (tmux's prefix, then d), then run it again from outside"
        ));
    }
    Ok(())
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

/// Starts the service if it isn't running, waits for its tmux session and becomes `tmux attach`.
/// Never starts a tmux server of its own: one started here would be this login's, and end with it.
fn attach_now() -> Result<i32, String> {
    if in_the_service() {
        out!("You're attached to it already. Detach with tmux's prefix, then d.");
        return Ok(0);
    }
    not_root("attaches to")?;
    let manager = manager();
    manager.here()?;
    tmux_ok()?;
    let service = manager.found()?;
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
        let started = !service.running();
        if started {
            service.start()?;
            out!("Started taskman in the background.");
        }
        wait_for_session(service.as_ref(), started)?;
    }
    // -N: should the server end before this connects, tmux would otherwise start one, in this
    // login, which the service's next start would then join.
    let mut attach = Command::new("tmux");
    attach.args(["-N", "-L", SOCKET, "attach-session", "-t", SESSION]).env_remove("TMUX");
    let (code, err) = run_attached(attach)?;
    // A server that ends while attached has tmux say "[server exited]" on its output and exit 1:
    // after a quit or a stop, taskman's end and not an error, so 0; after a crash, or taskman
    // killed, the manager starts it again or gives up, which is. One gone as it connects says why on
    // stderr.
    if code != 0 && tmux_out(&["has-session", "-t", SESSION]).is_none() {
        if err.trim().is_empty() {
            if service.ended_unexpectedly() {
                return Err(format!(
                    "taskman in the background ended unexpectedly: {}",
                    service.log()
                ));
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
fn wait_for_session(service: &dyn Found, started: bool) -> Result<(), String> {
    let start = std::time::Instant::now();
    let mut said = false;
    while tmux_out(&["has-session", "-t", SESSION]).is_none() {
        service.stopped(started)?;
        // Its taskman started, in a tmux this shell doesn't look in.
        elsewhere()?;
        if start.elapsed() > attach_wait() {
            return Err(format!(
                "the taskman service runs, but its tmux session isn't there: {}",
                service.log()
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
}
