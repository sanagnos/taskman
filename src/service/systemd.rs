//! The background service under systemd, on Linux: a user unit taskman writes and its user
//! manager runs (`Systemd`). The unit's text and quoting, what `systemctl show` says of it, and
//! `taskman service install`, `uninstall` and `status` built on them.

use super::{
    CALL, ENDING, Ending, Found, HELD, Installation, Manager, NOT_INSTALLED, START_BURST,
    START_MINUTES, State, Stop, StoppedRun, User, another_holds_the_state, call, kept_path,
    login_shell, not_inside, not_root, sh_quote, test_var, tmux_ok, usable_path,
};
use crate::cli::out;
use crate::keys;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// systemd's user manager, which runs the service on Linux.
pub struct Systemd;

impl Manager for Systemd {
    fn about(&self) -> &'static str {
        "Runs taskman in the background on a Linux machine with systemd, in a tmux session that \
         starts when\nthe machine boots, with nobody logged in, once lingering is on (install \
         turns it on where it can)."
    }

    fn install(&self) -> Result<i32, String> {
        install()
    }

    fn uninstall(&self) -> Result<i32, String> {
        uninstall()
    }

    fn status(&self) -> Result<i32, String> {
        status()
    }

    fn installed(&self) -> Result<Option<super::Installed>, String> {
        Ok(installed()?.map(|i| super::Installed(Box::new(i))))
    }

    fn here(&self) -> Result<(), String> {
        has_systemd()
    }

    fn found(&self) -> Result<Box<dyn Found>, String> {
        let user = User::me()?;
        let shown = show(&user)?;
        match shown.load.as_str() {
            "loaded" => {}
            "not-found" => return Err(NOT_INSTALLED.into()),
            _ => return Err(report(&shown, 0).0),
        }
        ours(&user, &shown, false)?;
        Ok(Box::new(Service { user, shown }))
    }

    /// In its cgroup, as a CLI session of its taskman is. `TASKMAN_TEST_CGROUP` names the file
    /// read instead of /proc/self/cgroup, so tests run inside the service don't count as in it.
    fn runs_this_process(&self) -> bool {
        let file = test_var("TASKMAN_TEST_CGROUP").unwrap_or("/proc/self/cgroup".into());
        let cgroup = std::fs::read_to_string(file).unwrap_or_default();
        cgroup.lines().any(|l| l.ends_with(&format!("/{UNIT}")))
    }

    fn log(&self) -> String {
        LOG.into()
    }

    /// 0 for a quit, which `Restart=on-failure` leaves stopped; `HELD`, which it doesn't restart
    /// (`RestartPreventExitStatus`); 1, a failure it restarts, within its start limit.
    fn exit_status(&self, end: &Ending) -> i32 {
        match end {
            Ending::Quit => 0,
            Ending::Held => HELD,
            _ => 1,
        }
    }

    /// systemd has a start limit of its own: the unit's.
    fn limits_starts(&self) -> bool {
        false
    }

    /// systemd's invocation id, which it gives the service's processes.
    fn run_id(&self) -> Option<String> {
        std::env::var("INVOCATION_ID").ok().filter(|id| !id.is_empty())
    }

    fn written(&self) -> Option<PathBuf> {
        usual_unit()
    }

    fn login_path(&self) -> &'static str {
        // The least systemd gives a user's services: distributions and environment.d add to it,
        // which only makes the check warn where it needn't.
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin"
    }
}

/// taskman's unit, as attach found it.
struct Service {
    user: User,
    shown: Shown,
}

impl Found for Service {
    fn program(&self) -> Option<String> {
        exec_program(&std::fs::read_to_string(&self.shown.fragment).ok()?)
    }

    fn running(&self) -> bool {
        self.shown.running()
    }

    fn start(&self) -> Result<(), String> {
        // A unit given up on (the start limit) starts again only once reset.
        let _ = systemctl(&["reset-failed", UNIT], CALL);
        // On one line: why systemd refused, and where it says to look.
        systemctl(&["start", UNIT], STOP)
            .map_err(|e| e.split_whitespace().collect::<Vec<_>>().join(" "))?;
        Ok(())
    }

    fn state(&self) -> Result<State, String> {
        Ok(state(&show(&self.user)?, monotonic_us()))
    }

    fn ended_unexpectedly(&self) -> bool {
        ended_unexpectedly(&self.user)
    }

    fn stopping(&self) -> bool {
        self.shown.active == "deactivating"
    }

    fn wait_stopped(&self) -> Result<(), String> {
        let until = Instant::now() + STOP;
        let mut stopped: Option<Instant> = None;
        let mut waited = false;
        loop {
            let shown = show(&self.user)?;
            if shown.active != "deactivating" {
                // Disabled, it may be an uninstall, which disables the unit, stops it, then removes
                // it: a moment for that, so this doesn't start what is being removed.
                let gone = shown.load != "loaded";
                let since = stopped.get_or_insert_with(Instant::now);
                if !waited || shown.enabled || gone || since.elapsed() > UNINSTALL {
                    return Ok(());
                }
            } else if shutting_down() {
                return Err("your user's systemd is shutting down, with the machine or your last \
                            login, so taskman can't start again now"
                    .into());
            } else if Instant::now() > until {
                return Err(ENDING.into());
            } else {
                waited = true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn run(&self) -> Option<String> {
        show(&self.user).ok().map(|s| s.run).filter(|run| !run.is_empty())
    }

    fn stopped(&self, run: Option<&str>) -> Result<bool, String> {
        let Some(run) = run.filter(|run| StoppedRun::is(run)) else { return Ok(false) };
        let until = Instant::now() + SUPERVISOR_ENDS;
        loop {
            match self::stopped(&show(&self.user)?, run) {
                Some(stopped) => return Ok(stopped),
                None if Instant::now() > until => return Err(ENDING.into()),
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    }
}

/// Whether the unit, whose start `run` the supervisor recorded a stop of, stays stopped; None
/// while that start is still ending. Not one started since, or that was removed or disabled, as
/// uninstall does before it stops it.
fn stopped(shown: &Shown, run: &str) -> Option<bool> {
    if shown.load != "loaded" || !shown.enabled || (!shown.run.is_empty() && shown.run != run) {
        return Some(false);
    }
    match shown.active.as_str() {
        "active" | "deactivating" | "reloading" | "refreshing" => None,
        active => Some(active == "inactive"),
    }
}

/// Whether the user manager is on its way out, as when the machine shuts down: it starts nothing.
fn shutting_down() -> bool {
    systemctl(&["show", "-P", "SystemState"], CALL).is_ok_and(|s| s.trim() == "stopping")
}

/// How long uninstall takes to remove a unit once it has stopped.
const UNINSTALL: Duration = Duration::from_secs(2);

/// How long the supervisor takes to end once it has recorded a stop: the tmux server's end, which
/// it bounds.
const SUPERVISOR_ENDS: Duration = Duration::from_secs(10);

/// How long a stop may take: the unit's own `TimeoutStopSec`, and a margin.
const STOP: Duration = Duration::from_secs(90);

/// The unit's name, for systemctl.
pub const UNIT: &str = "taskman.service";

/// How long after a crash the unit starts again.
const RESTART_SECS: u32 = 10;

/// The line install puts in the unit when it turned lingering on, so uninstall turns it off only
/// then: the unit file is where install's memory lives, as nothing goes into taskman's own state.
const LINGER_NOTE: &str = "# taskman-enabled-linger: yes";

/// The line before the time install recorded its PATH, for status to say how old it is: a file's
/// time changes with an edit or a copy.
const PATH_NOTE: &str = "# PATH recorded at install: ";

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

/// The taskman the unit in `text` runs, where install found it: `unit_text`'s `ExecStart`, its
/// quoting undone.
fn exec_program(text: &str) -> Option<String> {
    let line = text.lines().find_map(|l| l.strip_prefix("ExecStart="))?;
    let quoted = line.split_once(" -c \"")?.1.strip_suffix('"')?;
    // `systemd_quote`, undone.
    let mut run = String::new();
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => run.push(chars.next()?),
            '%' | '$' => {
                run.push(c);
                (chars.next()? == c).then_some(())?;
            }
            c => run.push(c),
        }
    }
    // The word after `exec`, `sh_quote`'s quoting undone.
    let mut exe = String::new();
    let mut chars = run.strip_prefix("exec ")?.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => exe.push(c),
                }
            },
            '\\' => exe.push(chars.next()?),
            ' ' => break,
            c => exe.push(c),
        }
    }
    (!exe.is_empty()).then_some(exe)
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
    ActiveEnterTimestampMonotonic,FragmentPath,StartLimitBurst,StartLimitIntervalUSec,\
    InvocationID,UnitFileState";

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
    /// Its last start (`Manager::run_id`); empty when it had none.
    pub run: String,
    /// It starts at boot or login, as install sets it up and uninstall undoes first.
    pub enabled: bool,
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
            "InvocationID" => s.run = value.into(),
            "UnitFileState" => s.enabled = value == "enabled",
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

/// Where systemd keeps what went wrong, as `report` ends a sentence with it.
const LOG: &str = "journalctl --user -u taskman says why";

/// What systemd says of the unit, as a `State`. `now_us` is CLOCK_MONOTONIC's time. A `Shown`
/// with no `LoadState` is systemd not answering, which `show` makes an error before this.
pub fn state(s: &Shown, now_us: u64) -> State {
    match s.load.as_str() {
        "loaded" => {}
        "not-found" => return State::NotInstalled,
        load => {
            let what = if load.is_empty() { "unknown" } else { load };
            return State::Broken(format!(
                "systemd can't load the service ({what}): systemctl --user status taskman says why"
            ));
        }
    }
    if s.running() {
        let for_secs = (s.since_us > 0).then(|| now_us.saturating_sub(s.since_us) / 1_000_000);
        return State::Running { for_secs, restarts: s.restarts };
    }
    match (s.active.as_str(), s.sub.as_str(), s.result.as_str()) {
        ("activating", "auto-restart" | "auto-restart-queued", _) => {
            State::Restarting(RESTART_SECS)
        }
        ("activating", ..) => State::Starting,
        ("deactivating", ..) => State::Stopping { failed: s.result != "success" },
        (_, _, "exit-code") if s.status == HELD => State::Stopped(Stop::Held),
        _ if s.gave_up() => State::Stopped(Stop::GaveUp(format!(
            "it was started {}, so systemd stopped starting it",
            s.limit_words()
        ))),
        ("inactive", _, "success") => State::Stopped(Stop::Quit),
        (_, _, result) => State::Stopped(Stop::Failed(result.into())),
    }
}

/// What `taskman service status` says of the unit, and its exit status (`service::report`).
pub fn report(s: &Shown, now_us: u64) -> (String, i32) {
    super::report(&state(s, now_us), LOG)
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
    out!("Attach with: taskman attach (and detach with {} q, then d)", crate::keys::prefix());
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
struct Installed {
    user: User,
    file: PathBuf,
    text: String,
    running: bool,
}

/// The service, for `taskman uninstall` (`service::installed`): None where there's no systemd,
/// for root (whose service isn't the user's), and where there's no unit taskman made in its
/// folder, a unit of the user's own there included, which stays. An error when it can't tell,
/// with systemd not answering and a unit file where the user manager would have read it, or when
/// another taskman.service shadows taskman's.
fn installed() -> Result<Option<Installed>, String> {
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
}

impl Installation for Installed {
    fn file(&self) -> &Path {
        &self.file
    }

    /// Stops the service, its taskman saving and quitting as on `prefix q`, and removes it, with
    /// lingering if install turned it on; says what it did.
    fn remove(&self) -> Result<(), String> {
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
        StoppedRun::forget();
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
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let Ok(shown) = show(user) else { return false };
        match (shown.active.as_str(), shown.sub.as_str()) {
            ("activating", "auto-restart" | "auto-restart-queued") | ("failed", _) => return true,
            ("active" | "activating" | "deactivating" | "reloading" | "refreshing", _) => {}
            _ => return false,
        }
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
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
    fn reads_the_program_the_unit_runs() {
        for exe in ["/home/tester/.local/bin/taskman", "/opt/it's here/taskman", "/x/%h$y\"\\z/t"] {
            for path in [None, Some("/usr/bin:/bin")] {
                let text = unit_text(&start(exe, path, false)).unwrap();
                assert_eq!(exec_program(&text).as_deref(), Some(exe), "{text}");
            }
        }
        assert_eq!(exec_program("[Service]\nExecStart=/bin/true\n"), None);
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
    fn only_a_stopped_start_is_started_again() {
        let unit = |active: &str| Shown {
            load: "loaded".into(),
            active: active.into(),
            run: "abc".into(),
            enabled: true,
            ..Shown::default()
        };
        assert_eq!(stopped(&unit("inactive"), "abc"), Some(true));
        // An id systemd no longer has isn't another start's.
        assert_eq!(stopped(&Shown { run: String::new(), ..unit("inactive") }, "abc"), Some(true));
        // Still ending.
        for active in ["active", "deactivating"] {
            assert_eq!(stopped(&unit(active), "abc"), None);
        }
        // Coming back, or failed.
        for active in ["activating", "failed"] {
            assert_eq!(stopped(&unit(active), "abc"), Some(false));
        }
        // Started since (by hand, or by install), disabled or removed (by uninstall): left alone,
        // even while it stops.
        for active in ["active", "deactivating", "inactive"] {
            assert_eq!(stopped(&Shown { run: "def".into(), ..unit(active) }, "abc"), Some(false));
            assert_eq!(stopped(&Shown { enabled: false, ..unit(active) }, "abc"), Some(false));
            let removed = Shown { load: "not-found".into(), ..unit(active) };
            assert_eq!(stopped(&removed, "abc"), Some(false));
        }
    }

    #[test]
    fn exit_statuses() {
        let statuses = [Ending::Quit, Ending::Held, Ending::Unsaid, Ending::Crashed]
            .map(|e| Systemd.exit_status(&e));
        assert_eq!(statuses, [0, HELD, 1, 1]);
        assert_eq!(Systemd.exit_status(&Ending::Failed("no config".into())), 1);
        assert!(!Systemd.limits_starts());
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
            // What an error in the service reads back as the shell it runs.
            prop_assert_eq!(super::super::recorded_shell(&text), Some("/bin/bash".to_string()));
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
