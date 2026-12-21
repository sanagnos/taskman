//! The background service under launchd, on macOS: a LaunchAgent taskman writes in
//! ~/Library/LaunchAgents and loads into the user's login session, the `gui/UID` domain
//! (`Launchd`). It runs while the user is logged in to the Mac: macOS starts a user's agents at
//! login and stops them at logout, and has nothing like systemd's lingering. The agent's text,
//! what launchctl says of it, and `taskman service install`, `uninstall` and `status`.
//!
//! launchd restarts the agent after any exit but 0 (`KeepAlive`), and has no start limit: the
//! supervisor counts its own starts and records why it stopped (`Starts`, `Stop::keep`), which is
//! what status reads, as `launchctl print`'s output isn't meant to be read by programs.

use super::{
    CALL, Ending, Found, Installation, LOGIN_FLAG, Manager, NOT_INSTALLED, SERVICE_VAR, Starts,
    State, Stop, User, another_holds_the_state, call, kept_path, login_shell, not_inside, not_root,
    service_taskman_holds_the_state, session_there, test_var, tmux_ok, usable_path,
};
use crate::cli::out;
use crate::{keys, process};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The agent's label, and its file's name. Fixed, and deliberately not made from the repository's
/// address (`CARGO_PKG_REPOSITORY`): a later rename would otherwise leave the agents already
/// installed under the old label, which no taskman would then find to remove.
pub const LABEL: &str = "io.github.sanagnos.taskman";

/// The line after the XML declaration of every agent taskman writes, by which install and
/// uninstall know their own. Never change it: the agents already installed are known by it.
const HEADER: &str =
    "<!-- Made by taskman service install; taskman service uninstall removes it. -->";

/// The property list's document type, as Apple's tools write it.
const DOCTYPE: &str = concat!(
    r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "#,
    r#""http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#
);

/// The start of the comment that says when install recorded its PATH, for status.
const PATH_NOTE: &str = "<!-- PATH recorded at install: ";

/// How long launchd waits after a crash before starting the agent again (`ThrottleInterval`, also
/// its default).
const THROTTLE_SECS: u32 = 10;

/// How long launchd gives the supervisor to stop before it kills it (`ExitTimeOut`): the
/// supervisor has taskman save and quit first, as systemd's `TimeoutStopSec`.
const EXIT_TIMEOUT_SECS: u32 = 45;

/// How long a loaded agent may go without a start before status says launchd isn't starting it:
/// turned off under Login Items, say.
const NEVER_RAN_SECS: i64 = 20;

/// What status and attach say of an agent launchd has loaded but doesn't start.
const NOT_STARTED: &str = "stopped: launchd has it loaded but hasn't started it. If taskman is \
    turned off in System Settings > General > Login Items & Extensions (Allow in the Background), \
    turn it on there, then: taskman attach";

/// How long unloading may take: the agent's own `ExitTimeOut`, and a margin.
const UNLOAD: Duration = Duration::from_secs(60);

/// What install, attach and uninstall say when there's no login session to load the agent into.
const NO_GUI: &str = "taskman service runs only while you're logged in at this Mac (its screen, or \
    Screen Sharing), and nobody is: over ssh alone, macOS runs no background services of yours. \
    Log in at the Mac, or turn on automatic login (System Settings > Users & Groups), then run \
    this again";

/// launchd, which runs the service on macOS.
pub struct Launchd;

impl Manager for Launchd {
    fn about(&self) -> &'static str {
        "Runs taskman in the background on a Mac, in a tmux session that starts when you log in to \
         the Mac\nand stops when you log out; it pauses while the Mac sleeps."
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
        Ok(installed()?.map(|agent| super::Installed(Box::new(agent))))
    }

    fn here(&self) -> Result<(), String> {
        logged_in()
    }

    fn found(&self) -> Result<Box<dyn Found>, String> {
        let user = User::me()?;
        let file = agent_file(&user);
        let Some(text) = own_agent(&file)? else { return Err(NOT_INSTALLED.into()) };
        // One that runs, started before its program went, is attached to.
        if !service_taskman_holds_the_state()
            && let Some(exe) = program_gone(&text)
        {
            return Err(format!(
                "the taskman service can't start: taskman isn't at {exe} any more: {INSTALL_AGAIN}"
            ));
        }
        Ok(Box::new(Service { file, loaded: loaded() }))
    }

    /// The service's tmux has `SERVICE_VAR` set to its supervisor's pid, which every pane and CLI
    /// session in it inherits. Inside only while that process is the service's supervisor (a
    /// `service run`): the variable could outlive it in a shell started from the service. One
    /// that can't be read counts, so uninstall refuses rather than end this shell part-way.
    fn runs_this_process(&self) -> bool {
        let Some(pid) = std::env::var(SERVICE_VAR).ok().and_then(|p| p.parse().ok()) else {
            return false;
        };
        match process::args(pid) {
            process::Read::Got(args) => {
                args.windows(2).any(|w| w[0] == b"service" && w[1] == b"run")
            }
            process::Read::Unknown => true,
            process::Read::Gone | process::Read::Foreign => false,
        }
    }

    fn log(&self) -> String {
        let file = User::me().map_or_else(
            |_| PathBuf::from("~/Library/Logs/taskman/service.log"),
            |user| log_file(&user),
        );
        format!("{} says why", crate::store::tilde(&file))
    }

    /// launchd starts it again after any exit but 0 (`KeepAlive`): 0 for a quit, and for another
    /// taskman on the state, which a start can't change; 1 for a failure.
    fn exit_status(&self, end: &Ending) -> i32 {
        match end {
            Ending::Quit | Ending::Held => 0,
            _ => 1,
        }
    }

    /// launchd has no start limit.
    fn limits_starts(&self) -> bool {
        true
    }

    /// attach doesn't start a service stopped under it again here: design.md says why.
    fn run_id(&self) -> Option<String> {
        None
    }

    fn written(&self) -> Option<PathBuf> {
        User::me().ok().map(|user| agent_file(&user)).filter(|file| file.is_file())
    }

    fn login_path(&self) -> &'static str {
        // launchd's for a user's agents; the plist sets no PATH.
        "/usr/bin:/bin:/usr/sbin:/sbin"
    }
}

/// The user's launchd domain: their login session's.
fn domain() -> String {
    // SAFETY: getuid reads no memory and can't fail.
    format!("gui/{}", unsafe { libc::getuid() })
}

/// The agent in the user's domain, for launchctl.
fn target() -> String {
    format!("{}/{LABEL}", domain())
}

/// `launchctl` with `args`.
fn launchctl(args: &[&str]) -> Result<String, String> {
    call("launchctl", args, CALL)
}

/// Fails unless the user has a login session on the Mac for the agent to run in. `launchctl
/// print`'s exit status alone is read: its output isn't meant for programs.
fn logged_in() -> Result<(), String> {
    if !cfg!(target_os = "macos") && test_var("TASKMAN_TEST_MANAGER").is_none() {
        return Err("taskman's LaunchAgent is for macOS".into());
    }
    match launchctl(&["print", &domain()]) {
        Ok(_) => Ok(()),
        // "Could not find domain for port identifier", or nothing said: no login session.
        Err(e) if e.contains("domain") || e.ends_with(" failed") => Err(NO_GUI.into()),
        Err(e) => Err(format!("launchctl couldn't read your login session: {e}")),
    }
}

/// Whether launchd has the agent loaded.
fn loaded() -> bool {
    launchctl(&["print", &target()]).is_ok()
}

/// Unloads the agent, waiting until launchd no longer has it: unloading returns before the agent
/// has gone, and loading it again meanwhile fails. Its supervisor has taskman save and quit.
fn unload() -> Result<(), String> {
    let _ = call("launchctl", &["bootout", &target()], UNLOAD);
    let until = Instant::now() + UNLOAD;
    while loaded() {
        if Instant::now() > until {
            return Err(format!(
                "launchd didn't unload taskman's service in {}s: run launchctl print {} to see \
                 why, then run this again",
                UNLOAD.as_secs(),
                target()
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

/// Loads the agent at `file`, which starts it (`RunAtLoad`).
fn load(file: &Path) -> Result<(), String> {
    // Turns on an agent `launchctl disable` turned off, which loading would otherwise refuse.
    let _ = launchctl(&["enable", &target()]);
    let file = file.to_str().ok_or("the agent's path isn't text")?;
    // Before the load, which may start it, and count its start, before bootstrap returns.
    let _ = crate::store::write_atomic(&loaded_file(), crate::util::now().to_string().as_bytes());
    launchctl(&["bootstrap", &domain(), file]).map_err(|e| {
        let _ = std::fs::remove_file(loaded_file());
        format!(
            "launchd wouldn't load taskman's service ({e}). If you turned taskman off in System \
             Settings > General > Login Items & Extensions (Allow in the Background), turn it on \
             there, then run this again"
        )
    })?;
    Ok(())
}

/// When install or attach last loaded the agent, in unix seconds: a start comes at once.
fn loaded_file() -> PathBuf {
    crate::store::state_dir().join("service-loaded")
}

/// Whether launchd has had the agent loaded a while, and hasn't started it since.
fn never_ran() -> bool {
    let at = std::fs::read_to_string(loaded_file()).ok().and_then(|t| t.trim().parse().ok());
    at.is_some_and(|at| unstarted_since(at, NEVER_RAN_SECS))
}

/// Whether launchd hasn't started it again after the failure the supervisor recorded, a while
/// after it would have: turned off under Login Items meanwhile, say.
fn never_restarted() -> bool {
    let at = std::fs::metadata(Stop::file()).and_then(|m| m.modified()).ok();
    let at = at.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    at.and_then(|d| i64::try_from(d.as_secs()).ok())
        .is_some_and(|at| unstarted_since(at, i64::from(THROTTLE_SECS) + NEVER_RAN_SECS))
}

/// Whether `wait` seconds have passed since `at` with no start counted since.
fn unstarted_since(at: i64, wait: i64) -> bool {
    crate::util::now() - at > wait && Starts::last().is_none_or(|last| last < at)
}

/// The agent's file.
fn agent_file(user: &User) -> PathBuf {
    user.home.join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

/// Where the supervisor's output goes: under ~/Library/Logs, which macOS doesn't guard as it does
/// Documents, Desktop or Downloads. A log launchd can't open there would fail every start.
fn log_file(user: &User) -> PathBuf {
    user.home.join("Library/Logs/taskman/service.log")
}

/// What the agent `taskman service install` writes runs: the program, the shell it starts through
/// and the PATH it carries, as for systemd.
pub struct Plist<'a> {
    pub exe: &'a Path,
    /// The user's login shell, from passwd.
    pub shell: &'a Path,
    /// The installing shell's PATH, put ahead of the login shell's by the supervisor: a login
    /// shell on macOS runs path_helper (/etc/zprofile, /etc/profile), which puts the system's
    /// folders first, so a PATH in the agent's environment wouldn't survive it.
    pub path: Option<&'a str>,
    /// When the PATH was recorded, in unix seconds.
    pub path_at: i64,
    /// The folder it runs in: the user's home.
    pub home: &'a Path,
    pub log: &'a Path,
    /// The installing shell's locale (`LANG`, `LC_*`): launchd gives its jobs none, and a login
    /// shell sets none, so sessions would otherwise run in the C locale.
    pub locale: &'a [(String, String)],
}

/// `s` as XML text, which it can be (`xml_text`).
fn xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

/// Whether XML can hold `s`: no control characters, nor the two it rules out.
fn xml_text(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}'))
}

/// `s` from XML text, as `xml` and Apple's tools write it.
fn unxml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The installing shell's locale, for the agent: `LANG` and `LC_*` as it has them.
fn locale() -> Vec<(String, String)> {
    locale_of(std::env::vars_os())
}

/// `locale` from `vars`. A name or value that isn't UTF-8 is left out: `env::vars` would panic on
/// one, and the property list can't hold it.
fn locale_of(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = vars
        .into_iter()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, v)| {
            (k == "LANG"
                || k.strip_prefix("LC_")
                    .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_uppercase())))
                && !v.is_empty()
                && xml_text(v)
        })
        .collect();
    vars.sort();
    vars
}

/// `p` as text for the agent: absolute, with no control characters, which XML can't hold.
/// `what` names it in the error: "the program at".
fn absolute<'a>(p: &'a Path, what: &str) -> Result<&'a str, String> {
    p.to_str()
        .filter(|t| t.starts_with('/') && xml_text(t))
        .ok_or_else(|| format!("can't run taskman as a service with {what} {}", p.display()))
}

/// The agent's property list, for `agent`. Fails for a path XML can't hold (control characters)
/// or a program path that isn't absolute.
pub fn plist_text(agent: &Plist) -> Result<String, String> {
    let exe = absolute(agent.exe, "the program at")?;
    let home = absolute(agent.home, "the home folder")?;
    let log = absolute(agent.log, "a log at")?;
    let shell = login_shell(agent.shell);
    let mut args = vec![exe, "service", "run", LOGIN_FLAG, shell];
    let mut notes = String::new();
    if let Some(path) = agent.path.filter(|p| usable_path(p) && xml_text(p)) {
        args.extend(["--path", path]);
        notes.push_str(&format!("{PATH_NOTE}{} -->\n", crate::util::iso(agent.path_at)));
    }
    let args: String = args.iter().map(|a| format!("\t\t<string>{}</string>\n", xml(a))).collect();
    let mut env = String::new();
    if !agent.locale.is_empty() {
        env.push_str("\t<!-- The locale of the shell install ran in: launchd gives none. -->\n");
        env.push_str("\t<key>EnvironmentVariables</key>\n\t<dict>\n");
        for (k, v) in agent.locale {
            env.push_str(&format!("\t\t<key>{}</key>\n\t\t<string>{}</string>\n", xml(k), xml(v)));
        }
        env.push_str("\t</dict>\n");
    }
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
{HEADER}
{notes}{DOCTYPE}
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<!-- The supervisor: through the login shell, it starts taskman in tmux, waits for it and ends
	     with its exit status. -->
	<key>ProgramArguments</key>
	<array>
{args}	</array>
{env}	<key>WorkingDirectory</key>
	<string>{home}</string>
	<key>RunAtLoad</key>
	<true/>
	<!-- Started again after a crash; not after a quit, which ends it with 0. -->
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ThrottleInterval</key>
	<integer>{THROTTLE_SECS}</integer>
	<!-- A stop signals the supervisor, which has taskman quit and save first. -->
	<key>ExitTimeOut</key>
	<integer>{EXIT_TIMEOUT_SECS}</integer>
	<!-- Not throttled as a background job is: the sessions in it are interactive work. -->
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#,
        home = xml(home),
        log = xml(log),
    ))
}

/// The program the agent in `text` runs: taskman, where install found it.
fn program(text: &str) -> Option<String> {
    let rest = text.split_once("<key>ProgramArguments</key>")?.1;
    let (word, _) = rest.split_once("<string>")?.1.split_once("</string>")?;
    Some(unxml(word))
}

/// The program of the agent in `text`, when it's gone: moved, or removed without `taskman
/// uninstall`. launchd's start then fails before taskman can count it, so it says nothing of it.
fn program_gone(text: &str) -> Option<String> {
    program(text).filter(|exe| !Path::new(exe).exists())
}

/// What to do about a program that's gone.
const INSTALL_AGAIN: &str = "run taskman service install with the one you use";

/// When the agent's `text` says install recorded its PATH, in unix seconds.
fn path_recorded(text: &str) -> Option<i64> {
    text.lines()
        .find_map(|l| l.strip_prefix(PATH_NOTE))
        .and_then(|rest| rest.strip_suffix(" -->"))
        .and_then(crate::util::parse_ts)
}

/// The agent at `file` when taskman wrote it, None when there's none, and an error when what's
/// there isn't taskman's (the user's own, or a link): install and uninstall leave those alone.
fn own_agent(file: &Path) -> Result<Option<String>, String> {
    match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("couldn't read {}: {e}", crate::store::tilde(file))),
        Ok(m) if !m.file_type().is_file() => return Err(not_taskmans(file)),
        Ok(_) => {}
    }
    let text = std::fs::read_to_string(file)
        .map_err(|e| format!("couldn't read {}: {e}", crate::store::tilde(file)))?;
    if text.lines().nth(1) == Some(HEADER) { Ok(Some(text)) } else { Err(not_taskmans(file)) }
}

fn not_taskmans(file: &Path) -> String {
    format!(
        "{} isn't an agent taskman made: rename or remove it, then run this again",
        crate::store::tilde(file)
    )
}

/// Where the agent is, for launchd.
#[derive(Clone, Copy)]
enum Load {
    /// Nobody is logged in at the Mac, so there's nowhere to load it.
    NoLogin,
    Unloaded,
    Loaded,
}

impl Load {
    fn now() -> Self {
        if logged_in().is_err() {
            Load::NoLogin
        } else if loaded() {
            Load::Loaded
        } else {
            Load::Unloaded
        }
    }
}

/// What launchd and the supervisor's record say of the agent. Loaded, with no tmux session and no
/// taskman: the supervisor's record says why it stopped, or a failure, which launchd follows with
/// a start; no record yet is a supervisor that has just started.
fn state(load: Load) -> State {
    match load {
        Load::NoLogin => {
            return State::Broken(
                "stopped: it runs while you're logged in at this Mac, and nobody is".into(),
            );
        }
        Load::Unloaded => {
            return State::Broken(
                "stopped: installed, but launchd hasn't loaded it. taskman attach starts it".into(),
            );
        }
        Load::Loaded => {}
    }
    if session_there() {
        let for_secs = Starts::last().and_then(|at| u64::try_from(crate::util::now() - at).ok());
        return State::Running { for_secs, restarts: 0 };
    }
    if service_taskman_holds_the_state() {
        return State::Starting;
    }
    match Stop::kept() {
        Some(Stop::Failed(_)) if never_restarted() => State::Broken(NOT_STARTED.into()),
        Some(Stop::Failed(_)) => State::Restarting(THROTTLE_SECS),
        Some(stop) => State::Stopped(stop),
        None if never_ran() => State::Broken(NOT_STARTED.into()),
        None => State::Starting,
    }
}

/// What status adds after the state, about when it runs.
const RUNS_WHILE: &str = "Runs while you're logged in to this Mac: it starts when you log in, \
    stops when you log out, and pauses while the Mac sleeps";

fn install() -> Result<i32, String> {
    not_root("sets up")?;
    logged_in()?;
    let user = User::me()?;
    let file = agent_file(&user);
    own_agent(&file)?;
    tmux_ok()?;
    let exe =
        std::env::current_exe().map_err(|e| format!("couldn't tell where taskman is: {e}"))?;
    let path = std::env::var("PATH").ok().and_then(|p| kept_path(&p, Path::is_dir));
    let log = log_file(&user);
    let text = plist_text(&Plist {
        exe: &exe,
        shell: &user.shell,
        path: path.as_deref(),
        path_at: crate::util::now(),
        home: &user.home,
        log: &log,
        locale: &locale(),
    })?;
    for dir in [file.parent(), log.parent()].into_iter().flatten() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("couldn't make {}: {e}", crate::store::tilde(dir)))?;
    }
    crate::store::write_atomic(&file, text.as_bytes())
        .map_err(|e| format!("couldn't write {}: {e}", crate::store::tilde(&file)))?;
    let was_loaded = loaded();
    if was_loaded && service_taskman_holds_the_state() {
        out!("Installed again. taskman runs in the service already; the change applies when it");
        out!("next starts: quit it ({} q in it), then taskman attach starts it.", keys::prefix());
    } else if let Some(who) = another_holds_the_state() {
        // Loading starts it, and its taskman would only stop again, held. Attach loads it.
        if was_loaded {
            unload()?;
        }
        Starts::reset();
        out!("Installed, but not started: another taskman is running{who} on the same state.");
        out!("Quit it ({} q), then taskman attach starts the service.", keys::prefix());
    } else {
        // Loaded again, so launchd reads the agent as it is now.
        if was_loaded {
            unload()?;
        }
        Starts::reset();
        load(&file)?;
        out!("Installed: taskman runs in the background, in tmux.");
    }
    out!("Attach with: taskman attach (and detach with {} q, then d)", crate::keys::prefix());
    if path_recorded(&text).is_none() {
        out!("This shell's PATH can't go in the service: its sessions get a login's PATH.");
    }
    out!("It runs while you're logged in to this Mac: it starts when you log in and stops when");
    out!("you log out. While the Mac sleeps it pauses: System Settings > Energy (or Battery) can");
    out!("keep it awake. macOS may say \"Background Items Added\": that's this service.");
    Ok(0)
}

fn uninstall() -> Result<i32, String> {
    not_root("removes")?;
    let user = User::me()?;
    let file = agent_file(&user);
    // Before anything changes: only taskman's own agent is stopped and removed.
    match own_agent(&file)? {
        Some(_) => {
            not_inside("taskman service uninstall")?;
            InstalledAgent { file, user }.remove()?;
        }
        None => out!("The taskman service isn't installed."),
    }
    Ok(0)
}

/// The agent taskman installed, for removing it.
struct InstalledAgent {
    file: PathBuf,
    user: User,
}

/// The agent, for `taskman uninstall` (`service::installed`): None for root (whose agent isn't
/// the user's), where there's none and where there's one that isn't taskman's; an error when it
/// can't be read, which would otherwise leave taskman's agent loaded with no program to run.
fn installed() -> Result<Option<InstalledAgent>, String> {
    // SAFETY: getuid reads no memory and can't fail.
    if unsafe { libc::getuid() } == 0 {
        return Ok(None);
    }
    let user = User::me()?;
    let file = agent_file(&user);
    match own_agent(&file) {
        Ok(agent) => Ok(agent.map(|_| InstalledAgent { file, user })),
        // The user's own, which `taskman uninstall` leaves alone; but not one it can't read.
        Err(e) if e == not_taskmans(&file) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Installation for InstalledAgent {
    fn file(&self) -> &Path {
        &self.file
    }

    /// Unloads the agent, its taskman saving and quitting as on `prefix q`, and removes it. With
    /// no login session there's nothing loaded: only the file goes.
    fn remove(&self) -> Result<(), String> {
        if logged_in().is_ok() && loaded() {
            if service_taskman_holds_the_state() {
                out!("Stopping taskman: it saves and quits as on {} q.", keys::prefix());
            }
            unload().map_err(|e| format!("couldn't stop the taskman service: {e}"))?;
        }
        // A tmux server from before the server was the supervisor's child (it ran as a daemon,
        // which launchd doesn't end with the job), its supervisor killed before it could stop it:
        // with its taskman, still holding the state. Unloaded, the service has no server of its
        // own.
        super::stop_leftover();
        std::fs::remove_file(&self.file)
            .map_err(|e| format!("couldn't remove {}: {e}", crate::store::tilde(&self.file)))?;
        Starts::reset();
        let _ = std::fs::remove_file(loaded_file());
        out!("Removed the taskman service.");
        let log = log_file(&self.user);
        if log.exists() {
            out!("Its log stays at {}.", crate::store::tilde(&log));
        }
        Ok(())
    }
}

fn status() -> Result<i32, String> {
    not_root("reads")?;
    let user = User::me()?;
    let Some(text) = own_agent(&agent_file(&user))? else {
        let (line, code) = super::report(&State::NotInstalled, "");
        out!("{line}");
        return Ok(code);
    };
    let gone = program_gone(&text);
    let running = service_taskman_holds_the_state();
    let (line, code) = match &gone {
        Some(exe) if !running => {
            (format!("stopped: taskman isn't at {exe} any more: {INSTALL_AGAIN}"), 3)
        }
        _ => super::report(&state(Load::now()), &Launchd.log()),
    };
    out!("{line}");
    if let Some(exe) = gone.filter(|_| running) {
        out!("taskman isn't at {exe} any more, so it won't start again once it stops:");
        out!("{INSTALL_AGAIN}.");
    }
    out!("{RUNS_WHILE}.");
    if let Some(at) = path_recorded(&text) {
        let when = crate::util::ago_words(crate::util::now() - at);
        out!("PATH: recorded when you installed, {when}; run install again after changing it");
    }
    Ok(code)
}

/// taskman's agent, as attach found it.
struct Service {
    file: PathBuf,
    loaded: bool,
}

impl Found for Service {
    fn program(&self) -> Option<String> {
        program(&std::fs::read_to_string(&self.file).ok()?)
    }

    /// Running, or launchd starting it: a supervisor still in a slow login shell is left to start.
    fn running(&self) -> bool {
        self.loaded && state(Load::Loaded).coming()
    }

    /// Loads it again, so launchd reads the agent as it is now, after a reinstall, and starts it:
    /// a start by hand, which forgets the supervisor's starts, as one gave up on included.
    fn start(&self) -> Result<(), String> {
        if loaded() {
            unload()?;
        }
        Starts::reset();
        load(&self.file)
    }

    /// Attach found someone logged in (`here`): only whether it's loaded is looked at again.
    fn state(&self) -> Result<State, String> {
        Ok(state(if loaded() { Load::Loaded } else { Load::Unloaded }))
    }

    /// From the supervisor's record, which it writes before it stops its tmux server: a failure,
    /// which launchd follows with a start, a give-up, or a stop taskman didn't quit on (which
    /// status counts as a failure too). Looks for up to 2 seconds, as the supervisor ends a moment
    /// after its tmux.
    fn ended_unexpectedly(&self) -> bool {
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            match Stop::kept() {
                Some(Stop::Failed(_) | Stop::GaveUp(_) | Stop::Forced) => return true,
                Some(Stop::Quit | Stop::Held) => return false,
                None => {}
            }
            if Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// launchctl's exit status doesn't say; nor is the rest below used, as with `Manager::run_id`.
    fn stopping(&self) -> bool {
        false
    }

    fn wait_stopped(&self) -> Result<(), String> {
        Ok(())
    }

    fn run(&self) -> Option<String> {
        None
    }

    fn stopped(&self, _run: Option<&str>) -> Result<bool, String> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent<'a>(exe: &'a str, path: Option<&'a str>) -> Plist<'a> {
        Plist {
            exe: Path::new(exe),
            shell: Path::new("/bin/zsh"),
            path,
            path_at: 1_700_000_000,
            home: Path::new("/Users/tester"),
            log: Path::new("/Users/tester/Library/Logs/taskman/service.log"),
            locale: &[],
        }
    }

    #[test]
    fn agent_file_text() {
        let text =
            plist_text(&agent("/opt/homebrew/bin/taskman", Some("/opt/homebrew/bin:/usr/bin")))
                .unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], r#"<?xml version="1.0" encoding="UTF-8"?>"#);
        assert_eq!(lines[1], HEADER);
        assert!(text.contains(&format!("<string>{LABEL}</string>")));
        // taskman itself, which goes on through the login shell, so macOS names taskman.
        let words = [
            "/opt/homebrew/bin/taskman",
            "service",
            "run",
            "--login-shell",
            "/bin/zsh",
            "--path",
            "/opt/homebrew/bin:/usr/bin",
        ];
        let array: String = words.iter().map(|w| format!("\t\t<string>{w}</string>\n")).collect();
        assert!(text.contains(&format!("<array>\n{array}\t</array>")), "{text}");
        // What an error in the service reads back as the shell it runs.
        assert_eq!(super::super::recorded_shell(&text).as_deref(), Some("/bin/zsh"));
        assert!(text.contains("<key>SuccessfulExit</key>\n\t\t<false/>"));
        assert!(text.contains("<key>ThrottleInterval</key>\n\t<integer>10</integer>"));
        assert!(text.contains("<key>ExitTimeOut</key>\n\t<integer>45</integer>"));
        assert!(text.contains("<key>ProcessType</key>\n\t<string>Interactive</string>"));
        assert!(text.contains("<string>/Users/tester/Library/Logs/taskman/service.log</string>"));
        assert_eq!(path_recorded(&text), Some(1_700_000_000));
        // No PATH, no note.
        let bare = plist_text(&agent("/usr/local/bin/taskman", None)).unwrap();
        assert!(bare.contains("<string>/bin/zsh</string>\n\t</array>"), "{bare}");
        assert_eq!(path_recorded(&bare), None);
    }

    #[test]
    fn quotes_what_xml_would_read() {
        let text = plist_text(&agent("/Users/a&b/<bin>/task'man", Some("/x \"y\"/bin"))).unwrap();
        assert!(text.contains("<string>/Users/a&amp;b/&lt;bin&gt;/task'man</string>"));
        assert!(text.contains("<string>/x \"y\"/bin</string>"));
        assert_eq!(program(&text).as_deref(), Some("/Users/a&b/<bin>/task'man"));
        // What XML can't hold: no agent, nor a PATH.
        assert!(plist_text(&agent("/bin/task\u{FFFE}man", None)).is_err());
        assert!(
            !plist_text(&agent("/bin/taskman", Some("/a\u{FFFF}"))).unwrap().contains("--path")
        );
        assert!(plist_text(&agent("taskman", None)).is_err());
        assert!(plist_text(&agent("/bin/task\nman", None)).is_err());
    }

    #[test]
    fn carries_the_locale() {
        let locale =
            [("LANG".to_string(), "en_GB.UTF-8".to_string()), ("LC_CTYPE".into(), "C".into())];
        let text = plist_text(&Plist { locale: &locale, ..agent("/usr/local/bin/taskman", None) })
            .unwrap();
        assert!(text.contains(
            "\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>LANG</key>\n\t\t<string>\
             en_GB.UTF-8</string>\n\t\t<key>LC_CTYPE</key>\n\t\t<string>C</string>\n\t</dict>\n"
        ));
        let none = plist_text(&agent("/usr/local/bin/taskman", None)).unwrap();
        assert!(!none.contains("EnvironmentVariables"));
    }

    #[test]
    fn takes_the_locale_past_variables_that_arent_utf8() {
        use std::os::unix::ffi::OsStringExt;
        let os = |s: &str| std::ffi::OsString::from(s);
        let bad = || std::ffi::OsString::from_vec(vec![b'a', 0xff, b'b']);
        let vars = [
            (os("PATH"), bad()),
            (os("LC_CTYPE"), os("C")),
            (os("LC_ALL"), bad()),
            (bad(), os("en_US.UTF-8")),
            (os("LANG"), os("en_GB.UTF-8")),
            (os("LC_lower"), os("C")),
            (os("LC_TIME"), os("")),
        ];
        let want = [("LANG", "en_GB.UTF-8"), ("LC_CTYPE", "C")];
        let want: Vec<_> = want.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(locale_of(vars), want);
    }

    #[test]
    fn says_when_its_program_is_gone() {
        let here = std::env::current_exe().unwrap();
        let text = plist_text(&agent(here.to_str().unwrap(), None)).unwrap();
        assert_eq!(program_gone(&text), None);
        let text = plist_text(&agent("/nonexistent/taskman", None)).unwrap();
        assert_eq!(program_gone(&text).as_deref(), Some("/nonexistent/taskman"));
    }

    #[test]
    fn a_loaded_agent_that_never_starts() {
        std::fs::create_dir_all(crate::store::state_dir()).unwrap();
        let now = crate::util::now();
        std::fs::write(loaded_file(), (now - 5).to_string()).unwrap();
        // Loaded a moment ago: it's starting.
        assert!(!never_ran());
        std::fs::write(loaded_file(), (now - 30).to_string()).unwrap();
        assert!(never_ran());
        // A start since the load.
        std::fs::write(Starts::file(), format!("{}\n", now - 29)).unwrap();
        assert!(!never_ran());
    }

    #[test]
    fn only_its_own_agent() {
        let dir = crate::store::state_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("agent.plist");
        assert_eq!(own_agent(&file), Ok(None));
        let text = plist_text(&agent("/usr/local/bin/taskman", None)).unwrap();
        std::fs::write(&file, &text).unwrap();
        assert_eq!(own_agent(&file), Ok(Some(text)));
        std::fs::write(&file, "<?xml version=\"1.0\"?>\n<plist/>\n").unwrap();
        assert!(own_agent(&file).unwrap_err().contains("isn't an agent taskman made"));
    }

    #[test]
    fn exit_statuses() {
        let statuses = [Ending::Quit, Ending::Held, Ending::Unsaid, Ending::Crashed]
            .map(|e| Launchd.exit_status(&e));
        assert_eq!(statuses, [0, 0, 1, 1]);
        assert!(Launchd.limits_starts());
    }
}
