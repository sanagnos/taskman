//! Running other programs (git, gh, token commands, the updater's tar) from the TUI's threads and
//! commands: with no terminal to prompt on, and a time limit, so a program waiting for input that
//! never comes, or a network that never answers, can't hold a ticket's refreshes, a form or an
//! update forever. What's still running when taskman quits is stopped with it ([`stop_all`]), and
//! when a command run from a shell is interrupted ([`stop_on_signals`]).

use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

/// Runs `cmd` to the end and returns its output, like `Command::output`, except that it:
/// - reads stdin from /dev/null and runs in a session of its own ([`own_session`]), so it can't
///   reach the terminal the TUI owns;
/// - has git, gh and ssh fail rather than prompt for credentials;
/// - gives up after `timeout`, stopping the whole group, with an error of kind `TimedOut`;
/// - is stopped, with its group, if taskman quits first ([`stop_all`]).
///
/// Failing to start keeps `Command::spawn`'s error, so `NotFound` still says it isn't installed.
pub fn run(cmd: &mut Command, timeout: Duration) -> io::Result<Output> {
    unless_interrupted(run_inner(cmd, None, timeout, true, Bounds::default()))
}

/// How much of its stderr [`run_bounded`] keeps: git's own errors are a few lines.
pub const STDERR_KEPT: usize = 16 << 10;

/// [`run`] for a program whose output another chooses (a sandboxed session's clone, so Linux
/// only), which could write gigabytes of it: stderr's first [`STDERR_KEPT`] bytes are kept and the
/// rest read and dropped, never stopping it; and with `cap`, it's stopped (with its group) once it
/// has written more than `cap` bytes to stdout, an Err of kind `FileTooLarge` then.
#[cfg(target_os = "linux")]
pub fn run_bounded(cmd: &mut Command, timeout: Duration, cap: Option<usize>) -> io::Result<Output> {
    let bounds = Bounds { stdout: cap, stderr: Some(STDERR_KEPT) };
    unless_interrupted(run_inner(cmd, None, timeout, true, bounds))
}

/// What [`run_inner`] reads of a program's output: all of it, unless bounded.
#[derive(Clone, Copy, Default)]
struct Bounds {
    /// Past this many bytes on stdout, the program is stopped.
    stdout: Option<usize>,
    /// Past this many bytes on stderr, the rest is read and dropped.
    stderr: Option<usize>,
}

/// [`run`], with `input` on stdin instead of /dev/null. The time limit covers writing it too: a
/// program that never reads it is stopped at the limit like any other.
pub fn run_with_input(cmd: &mut Command, input: Vec<u8>, timeout: Duration) -> io::Result<Output> {
    unless_interrupted(run_inner(cmd, Some(input), timeout, true, Bounds::default()))
}

/// [`run_with_input`] for a program whose output another machine chooses: bounded as
/// [`run_bounded`]'s is.
#[cfg(target_os = "macos")]
pub fn run_with_input_bounded(
    cmd: &mut Command,
    input: Vec<u8>,
    timeout: Duration,
    cap: usize,
) -> io::Result<Output> {
    let bounds = Bounds { stdout: Some(cap), stderr: Some(STDERR_KEPT) };
    unless_interrupted(run_inner(cmd, Some(input), timeout, true, bounds))
}

/// [`run`] for a git that changes worktrees (`worktree add`, `worktree remove`), which the quit
/// waits for and [`stop_all`] leaves to finish if it hasn't: stopped part-way, git leaves a
/// worktree half-made or half-removed. At the time limit git itself is killed before the rest of
/// its group is asked to end ([`stop_leader_first`]).
pub fn run_past_quit(cmd: &mut Command, timeout: Duration) -> io::Result<Output> {
    unless_interrupted(run_inner(cmd, None, timeout, false, Bounds::default()))
}

/// The process groups [`run`] started that haven't been reaped, by id, for [`stop_all`].
struct Live {
    groups: Vec<libc::pid_t>,
    /// Helpers being started, not yet in `groups` (`Starting`), and those that finished starting
    /// once `stop_all` had run, until they're reaped: `stop_all` waits for them.
    starting: usize,
    /// `stop_all` has run: nothing starts from now on.
    stopped: bool,
    /// The groups `stop_all` asked to end, and when: those it found, and those that finished
    /// starting after. It kills them all once their grace is up.
    asked: Vec<(libc::pid_t, Instant)>,
}

static LIVE: Mutex<Live> =
    Mutex::new(Live { groups: Vec::new(), starting: 0, stopped: false, asked: Vec::new() });

/// The live groups. A child is reaped, and its id leaves them, under this lock, so `stop_all`
/// never signals an id that has passed to another group meanwhile.
fn live() -> MutexGuard<'static, Live> {
    LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long [`stop_all`] gives the groups it asked to end before it kills them, and [`stop`] a
/// helper at its time limit: what a helper that doesn't end when asked takes beyond its limit,
/// which a caller with a time of its own to keep takes off the limit it gives (`hook::git_limit`).
pub const STOP_GRACE: Duration = Duration::from_millis(250);

/// [`STOP_GRACE`], or in a test the grace its thread set, so a test on a slow machine can give a
/// trap time to run.
fn stop_grace() -> Duration {
    #[cfg(test)]
    if let Some(grace) = tests::GRACE.get() {
        return grace;
    }
    STOP_GRACE
}

/// How long [`stop_all`] waits for helpers still starting: forked, but not yet running the
/// program, so there's nothing to signal. Starting takes milliseconds; this only bounds an exec
/// that hangs, so the watchdog still ends taskman.
const START_WAIT: Duration = Duration::from_secs(2);

/// A helper [`run`] is starting (`Live::starting`), until dropped.
struct Starting;

impl Drop for Starting {
    fn drop(&mut self) {
        live().starting -= 1;
    }
}

/// Stops every group [`run`] started that is still running, and starts none from now on: for
/// taskman quitting, so a gh waiting on a locked keyring, say, doesn't outlive it. Each group is
/// asked to end (SIGTERM) and given [`STOP_GRACE`] before it's killed: git removes its lock files
/// on SIGTERM, but killed, a `git status` refreshing the index or a `git fetch` updating refs
/// leaves its `.lock` behind, and the next commit there fails. A helper still starting is waited
/// for (up to [`START_WAIT`]): between fork and exec it can't be signalled, and with taskman gone
/// it would run on with nothing to stop it.
pub fn stop_all() {
    let mut live = live();
    live.stopped = true;
    let begun = Instant::now();
    for &group in &live.groups {
        signal_group(group, libc::SIGTERM);
    }
    // Added to, not replaced: the watchdog runs this again while the quit's may still wait, and
    // what the first asked must still be killed.
    let groups: Vec<_> = live.groups.iter().map(|&g| (g, begun)).collect();
    live.asked.extend(groups);
    // `run` reaps a group's leader once its pipes close, and the group leaves the list; what's
    // left of it then holds no pipe (a process that ignores SIGTERM with its output elsewhere,
    // say), and is waited for by asking the group with signal 0. One that finishes starting
    // meanwhile asks itself to end and joins `asked` (`run_inner`), which a helper still starting
    // keeps this waiting for. A group seen empty is dropped, so its id, free to be reused from
    // then on, isn't killed at the end.
    let left = |live: &Live, group| live.groups.contains(&group) || group_exists(group);
    loop {
        let mut asked = std::mem::take(&mut live.asked);
        asked.retain(|&(g, _)| left(&live, g));
        live.asked = asked;
        let waiting = live.asked.iter().any(|&(_, at)| at.elapsed() < STOP_GRACE)
            || live.starting > 0 && begun.elapsed() < START_WAIT;
        if !waiting {
            break;
        }
        drop(live);
        std::thread::sleep(Duration::from_millis(5));
        live = self::live();
    }
    // Every group asked that was there when last looked at, not only those still listed. A
    // listed one hasn't been reaped, so its id is still its own. A reaped one's id can't pass to
    // another group while anything is left in it; once nothing is, the kill finds no one, unless
    // pids wrapped around in that moment and a new process made itself a group leader under it.
    // That moment is any sleep between two looks, not only the last: a group that empties in one
    // and whose id is taken before the next look is found there and killed here. It needs the
    // pid counter to come round to that very id within milliseconds, so it's left (see `stop`).
    live.groups.clear();
    for (group, _) in std::mem::take(&mut live.asked) {
        signal_group(group, libc::SIGKILL);
    }
}

/// The command has handed the terminal to a program of its own ([`hand_off_terminal`]).
static HANDED_OFF: AtomicBool = AtomicBool::new(false);

/// A signal is ending the command ([`stop_on_signals`]).
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// For a command run from a shell (`taskman status`, `add`, `update`...): ctrl+c, a SIGTERM or the
/// terminal closing stops the helpers it started ([`stop_all`]), then ends it as the signal would
/// have, so the shell sees the signal (status 130 for ctrl+c) and a script looping over commands
/// stops. Left to the signal, the command would end alone: its helpers run in sessions of their own
/// ([`own_session`]), which the terminal's ctrl+c and hangup don't reach, and would run on to
/// their time limit. For a hook too, which a CLI may end with SIGTERM while it waits for git. Not
/// for the TUI, whose quit stops them. A signal the command was started ignoring stays ignored:
/// `nohup taskman update`, or `taskman status &` from a script, whose shell ignores ctrl+c for it,
/// carries on as before.
pub fn stop_on_signals() {
    let caught: Vec<i32> =
        [libc::SIGINT, libc::SIGTERM, libc::SIGHUP].into_iter().filter(|&s| !ignored(s)).collect();
    // Without the handlers, the signals end the command as they did.
    let Ok(mut signals) = signal_hook::iterator::Signals::new(caught) else {
        return;
    };
    std::thread::spawn(move || {
        for signal in signals.forever() {
            if FORWARD_TO.load(Ordering::SeqCst) == FORWARD_SOON {
                // Kept for the process once it has started; `forward_signals` sends it.
                PENDING.store(signal, Ordering::SeqCst);
            }
            let to = FORWARD_TO.load(Ordering::SeqCst);
            if to == FORWARD_SOON {
                continue;
            }
            if to > 0 {
                // SAFETY: kill sends a signal and touches no memory.
                unsafe { libc::kill(to, signal) };
                continue;
            }
            if signal != libc::SIGTERM && HANDED_OFF.load(Ordering::Relaxed) {
                continue;
            }
            match defer(signal) {
                Deferred::No => {
                    let note = holds().unheld;
                    if !note.is_empty() {
                        say(note);
                    }
                }
                Deferred::First(note) => {
                    say(note);
                    continue;
                }
                Deferred::Same => continue,
                Deferred::Forced(note) => say(note),
            }
            end_by(signal);
        }
    });
}

/// Stops the helpers and removes the leftovers, then ends the command as `signal` would have.
pub fn end_by(signal: i32) {
    INTERRUPTED.store(true, Ordering::SeqCst);
    stop_all();
    remove_leftovers();
    let _ = signal_hook::low_level::emulate_default_handler(signal);
}

/// The holds taken ([`hold`]), the first signal that came meanwhile, and what the last hold
/// taken says to a signal it holds, and to a second that ends the command all the same.
struct Holds {
    count: usize,
    /// The first signal held, and when it came.
    pending: Option<(i32, Instant)>,
    note: &'static str,
    forced: &'static str,
    /// Said when the last hold goes and a signal held ends the command ([`Held::ending`]).
    ending: &'static str,
    /// Said when a signal ends the command with no hold taken ([`say_if_ended`]).
    unheld: &'static str,
}

static HOLDS: Mutex<Holds> =
    Mutex::new(Holds { count: 0, pending: None, note: "", forced: "", ending: "", unheld: "" });

fn holds() -> MutexGuard<'static, Holds> {
    HOLDS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Holds the signals [`stop_on_signals`] ends the command by until it's dropped: one that comes
/// meanwhile ends it then, and `note` is said on stderr as it comes, so the wait doesn't look
/// like a hang. A second ends it at once, as CLIs let a second interrupt do, saying `forced`:
/// what may have been lost. For a step that mustn't be cut in two, such as renewing the login
/// and saving what the service sent, as the old tokens are spent.
#[must_use = "the signals are held only until it's dropped"]
pub struct Held(());

pub fn hold(note: &'static str, forced: &'static str) -> Held {
    let mut holds = holds();
    holds.count += 1;
    holds.note = note;
    holds.forced = forced;
    Held(())
}

impl Held {
    /// What to say should a signal held end the command as the holds go, as when what the step
    /// was for didn't come of it; "" for nothing.
    pub fn ending(&self, note: &'static str) {
        holds().ending = note;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some((signal, ending)) = release() {
            if !ending.is_empty() {
                say(ending);
            }
            end_by(signal);
        }
    }
}

/// What came of a signal while holds may be taken.
#[derive(Debug, PartialEq)]
enum Deferred {
    /// None is taken: the signal ends the command now.
    No,
    /// The first while held: noted for when the holds go, and the hold's note to say.
    First(&'static str),
    /// Another within `SAME_PRESS` of the first, taken as the same keypress: some wrappers pass
    /// a ctrl+c on to the program the terminal has sent it to already.
    Same,
    /// A second while held: it ends the command now, saying this.
    Forced(&'static str),
}

/// What comes of `signal`, a first one held noted for when the holds go.
fn defer(signal: i32) -> Deferred {
    holds().defer(signal, Instant::now())
}

/// How soon after the first a signal is taken as the same one, passed on twice; later, it's the
/// user's second ctrl+c.
const SAME_PRESS: Duration = Duration::from_secs(1);

/// Says `note` on stderr, on a line of its own. A write that fails is no matter: the terminal may
/// have gone.
fn say(note: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "\n{note}");
}

/// What a signal that ends the command says from now on while no hold is taken; "" for nothing. For
/// between two tries of a step, when stopping at once is right but leaves something in doubt.
pub fn say_if_ended(note: &'static str) {
    holds().unheld = note;
}

/// Lets one hold go: the signal that came meanwhile, once none is left, and what to say as it
/// ends the command.
fn release() -> Option<(i32, &'static str)> {
    holds().release()
}

impl Holds {
    fn defer(&mut self, signal: i32, now: Instant) -> Deferred {
        if self.count == 0 {
            return Deferred::No;
        }
        match self.pending {
            Some((_, at)) if now.saturating_duration_since(at) < SAME_PRESS => Deferred::Same,
            Some(_) => Deferred::Forced(self.forced),
            None => {
                self.pending = Some((signal, now));
                Deferred::First(self.note)
            }
        }
    }

    fn release(&mut self) -> Option<(i32, &'static str)> {
        self.count = self.count.saturating_sub(1);
        if self.count > 0 {
            return None;
        }
        let ending = std::mem::take(&mut self.ending);
        self.pending.take().map(|(signal, _)| (signal, ending))
    }
}

/// Whether `signal` is ignored (SIG_IGN), as the program that started the command left it: a
/// handler would replace that, and its default action would then end the command.
pub fn ignored(signal: i32) -> bool {
    // SAFETY: a null new action only reads the current one into `old`, which is zeroed and ours.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut old) == 0
            && old.sa_sigaction == libc::SIG_IGN
    }
}

/// `result`, unless a signal is ending the command ([`stop_on_signals`]): then this never returns,
/// and the signal ends the process. Otherwise the command would go on to report the helpers it
/// stopped as failed, and could exit first, with a status that hides the interrupt.
pub fn unless_interrupted<T>(result: T) -> T {
    if INTERRUPTED.load(Ordering::SeqCst) {
        loop {
            std::thread::park();
        }
    }
    result
}

/// The paths a signal ending the command removes ([`Leftover`]).
struct Leftovers {
    paths: Vec<PathBuf>,
    /// A signal has removed them ([`remove_leftovers`]).
    removed: bool,
}

static LEFTOVERS: Mutex<Leftovers> = Mutex::new(Leftovers { paths: Vec::new(), removed: false });

fn leftovers() -> MutexGuard<'static, Leftovers> {
    LEFTOVERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A file or folder the command removes once it's done with it, which a signal ending the command
/// first removes too ([`stop_on_signals`]), after stopping the helpers: the updater's new binary,
/// staged beside the installed one, isn't left there. Until it's dropped.
pub struct Leftover(PathBuf);

impl Leftover {
    /// Makes `path` with `make` (writes the file, creates the folder) and holds it. Made under
    /// the lock a signal's removal takes, so the removal waits for a file still being written,
    /// and once it has run nothing more is made: this waits for the signal to end the command.
    /// When `make` fails, whatever it left is the caller's to remove, as without a signal.
    pub fn make<T>(path: &Path, make: impl FnOnce() -> io::Result<T>) -> io::Result<(Self, T)> {
        let mut leftovers = leftovers();
        if leftovers.removed {
            drop(leftovers);
            loop {
                std::thread::park();
            }
        }
        let made = make()?;
        leftovers.paths.push(path.to_path_buf());
        Ok((Self(path.to_path_buf()), made))
    }
}

impl Drop for Leftover {
    fn drop(&mut self) {
        let paths = &mut leftovers().paths;
        if let Some(i) = paths.iter().position(|p| *p == self.0) {
            paths.swap_remove(i);
        }
    }
}

/// Removes the leftovers held, waiting for one being made ([`Leftover::make`]), and makes none
/// from now on: the signal ends the command next.
fn remove_leftovers() {
    let mut leftovers = leftovers();
    leftovers.removed = true;
    for path in leftovers.paths.drain(..) {
        if std::fs::remove_file(&path).is_err() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// The process `stop_on_signals` passes its signals to, when there's one: 0 for none,
/// `FORWARD_SOON` while it starts.
static FORWARD_TO: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
const FORWARD_SOON: i32 = -1;
/// A signal that came while the process `FORWARD_TO` names was starting: 0 for none.
static PENDING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Has `stop_on_signals` keep SIGINT, SIGTERM and SIGHUP for a process about to start, before
/// it's started: a signal then would otherwise end the command and leave the process running.
pub fn forward_signals_soon() {
    PENDING.store(0, Ordering::SeqCst);
    FORWARD_TO.store(FORWARD_SOON, Ordering::SeqCst);
}

/// Has `stop_on_signals` pass SIGINT, SIGTERM and SIGHUP to `pid` rather than end the command, for
/// a command that runs `pid` in its terminal and ends once it does (`taskman attach`'s tmux),
/// sending it any that came while it started; 0 stops passing them. A signal kept a moment before
/// may reach `pid` twice, which a detach doesn't mind.
pub fn forward_signals(pid: i32) {
    FORWARD_TO.store(pid, Ordering::SeqCst);
    let pending = PENDING.swap(0, Ordering::SeqCst);
    if pid > 0 && pending > 0 {
        // SAFETY: kill sends a signal and touches no memory.
        unsafe { libc::kill(pid, pending) };
    }
}

/// The command has handed the terminal to a program and waits for it (`taskman resume`): from now
/// on ctrl+c and the hangup are the program's, and no longer end the command. A SIGTERM still does.
pub fn hand_off_terminal() {
    HANDED_OFF.store(true, Ordering::Relaxed);
}

fn run_inner(
    cmd: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    stopped_at_quit: bool,
    bounds: Bounds,
) -> io::Result<Output> {
    let mut deadline = Instant::now() + timeout;
    // How long `stop` gives the group at the limit, after asking it to end.
    let mut grace = stop_grace();
    // Without a terminal, ssh asks with an askpass program instead. Kept for a user who chose one
    // (some desktops set SSH_ASKPASS); otherwise ssh tries a built-in default, a bare X window.
    if ["SSH_ASKPASS", "SSH_ASKPASS_REQUIRE"].iter().all(|v| std::env::var_os(v).is_none()) {
        cmd.env("SSH_ASKPASS_REQUIRE", "never");
    }
    let starting = if stopped_at_quit {
        let mut live = live();
        if live.stopped {
            return Err(io::Error::other("taskman is quitting"));
        }
        live.starting += 1;
        Some(Starting)
    } else {
        None
    };
    let mut child = own_session(cmd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Held until it's reaped when `stop_all` ran while it started: asked to end as the rest
    // were, and killed at its own limit, cut to the same grace, while `stop_all` waits; what's
    // left of the group once it's reaped, `stop_all` kills.
    let _late = match starting {
        Some(starting) => {
            let mut live = live();
            let group = group_of(&child);
            if live.stopped {
                if let Some(g) = group {
                    signal_group(g, libc::SIGTERM);
                    live.asked.push((g, Instant::now()));
                }
                deadline = deadline.min(Instant::now() + STOP_GRACE);
                grace = Duration::ZERO;
                Some(starting)
            } else {
                live.groups.extend(group);
                drop(live);
                drop(starting);
                None
            }
        }
        None => None,
    };
    let stop = if stopped_at_quit { stop } else { stop_leader_first };
    // Written from its own thread, so the wait below keeps the time: stopping the group ends a
    // write that's stuck, and closing stdin when it's done is the program's end of input.
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    // Read both pipes at once, so a program filling one while we wait on the other can't stall.
    let (tx, rx) = mpsc::channel();
    let read = |pipe: Option<Box<dyn Read + Send>>, err: bool, most: Option<usize>| {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                if err {
                    // Kept to `most`, and the rest drained, so the program never waits on a full
                    // pipe.
                    let _ =
                        p.by_ref().take(most.map_or(u64::MAX, |m| m as u64)).read_to_end(&mut buf);
                    let _ = io::copy(&mut p, &mut io::sink());
                } else {
                    // One byte past the cap is enough to know it's passed.
                    let _ = p.take(most.map_or(u64::MAX, |m| m as u64 + 1)).read_to_end(&mut buf);
                }
            }
            let _ = tx.send((err, buf));
        });
    };
    let cap = bounds.stdout;
    read(child.stdout.take().map(|p| Box::new(p) as _), false, cap);
    read(child.stderr.take().map(|p| Box::new(p) as _), true, bounds.stderr);
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    // The pipes close when the program (and anything it started) exits.
    for _ in 0..2 {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((false, buf)) if cap.is_some_and(|c| buf.len() > c) => {
                let _ = stop(&mut child, timeout, grace);
                let c = cap.unwrap_or_default();
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    format!("it wrote more than {c} bytes"),
                ));
            }
            Ok((false, buf)) => stdout = buf,
            Ok((true, buf)) => stderr = buf,
            Err(_) => return Err(stop(&mut child, timeout, grace)),
        }
    }
    let mut pause = Duration::from_millis(1);
    loop {
        if let Some(status) = reap(&mut child)? {
            return Ok(Output { status, stdout, stderr });
        }
        if Instant::now() >= deadline {
            return Err(stop(&mut child, timeout, grace));
        }
        // Not past the limit, which a caller with a time of its own counts on.
        std::thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
        pause = (pause * 2).min(Duration::from_millis(50));
    }
}

/// Starts `cmd` in a session of its own, which has no controlling terminal: opening /dev/tty
/// fails, so a program that asks there (ssh for a passphrase or a new host, gpg with pinentry-tty)
/// fails at once instead of writing over the screen and spinning on input the TUI reads. A process
/// group alone isn't enough: it stays in taskman's session, and raw mode leaves TOSTOP off. The
/// child also leads a process group, whose id is its pid, so [`stop`] can end all it started. The
/// `pre_exec` makes std fork rather than posix_spawn, a cost design.md weighs.
pub fn own_session(cmd: &mut Command) -> &mut Command {
    // SAFETY: the closure runs in the child between fork and exec; it allocates nothing and calls
    // only setsid, which is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    }
}

/// `child.try_wait()`, its group leaving the live ones once it has ended.
fn reap(child: &mut Child) -> io::Result<Option<ExitStatus>> {
    let mut live = live();
    let status = child.try_wait();
    if !matches!(status, Ok(None)) {
        let group = group_of(child);
        live.groups.retain(|g| Some(*g) != group);
    }
    status
}

/// The id of the group `child` leads (`own_session`): its pid. The guard keeps a negated 0, 1 or
/// our own group from signalling anything else.
fn group_of(child: &Child) -> Option<libc::pid_t> {
    // SAFETY: getpgrp takes nothing and can't fail; it reads or writes no memory of ours.
    let ours = unsafe { libc::getpgrp() };
    libc::pid_t::try_from(child.id()).ok().filter(|&g| g > 1 && g != ours)
}

/// Sends `signal` to a whole group. A system call, not the `kill` program, which minimal images
/// (debian:*-slim) don't have.
fn signal_group(group: libc::pid_t, signal: libc::c_int) {
    // SAFETY: kill only sends a signal; it reads or writes no memory.
    unsafe { libc::kill(-group, signal) };
}

/// Whether any process is left in `group`, which signal 0 asks without sending anything. A group
/// whose members we may not signal (EPERM) still has them: only an empty one (ESRCH) is gone.
fn group_exists(group: libc::pid_t) -> bool {
    // SAFETY: kill only checks the group; it reads or writes no memory.
    let found = unsafe { libc::kill(-group, 0) } == 0;
    found || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Stops `child`'s whole process group (a hung `git fetch` waits on ssh, say) and says why. The
/// group is asked to end and given up to `grace` before it's killed, as at a quit ([`stop_all`]):
/// git killed part-way leaves its `.lock` files. The grace is a wait for the group to end, not a
/// sleep, so one that ends when asked costs milliseconds; `timeout` and `grace` together bound
/// what a helper that doesn't can take. `grace` is zero when it was asked already.
fn stop(child: &mut Child, timeout: Duration, grace: Duration) -> io::Error {
    let error = io::Error::new(
        io::ErrorKind::TimedOut,
        format!("it didn't finish within {}s", timeout.as_secs()),
    );
    let Some(group) = group_of(child) else {
        let _ = child.kill();
        let _ = child.wait();
        return error;
    };
    let asked = Instant::now();
    if !grace.is_zero() {
        signal_group(group, libc::SIGTERM);
    }
    // The order is `stop_all`'s. The leader is reaped under the list's lock as soon as it has
    // ended, since only then can the rest of the group be told from its zombie (signal 0 finds a
    // zombie too), and the group leaves the list with it. Until then the id is the group's own,
    // and a kill reaches nothing else. From then on the id is kept only by what's left in the
    // group, which signal 0 asks for each look: a group seen empty is never signalled again, and
    // the last look and the SIGKILL come in the same hold of the lock.
    //
    // That leaves a window, as in `stop_all`: what's left can end in any sleep between two looks
    // (up to 10 ms here, 5 in `stop_all`), and if pids wrapped around in that moment and a new
    // process made itself a group leader under the same id, the next look finds that group, and
    // the kill at the end of the grace reaches it. It needs the pid counter to come round to that
    // very id within milliseconds, so it's left. Keeping the leader's zombie unreaped (`waitid`
    // with `WNOWAIT`) would hold the id, but then signal 0 can't tell an empty group from that
    // zombie: every leader that ends when asked would cost the whole grace, or what it left would
    // be killed with none.
    let mut reaped = false;
    let mut pause = Duration::from_millis(1);
    loop {
        let mut live = live();
        if !reaped && !matches!(child.try_wait(), Ok(None)) {
            reaped = true;
            live.groups.retain(|g| *g != group);
            // What's left is still a quit's to stop, which finds it among the groups asked now
            // that it's off the list: it waits for it and kills it as this would, should taskman
            // end before this does.
            if group_exists(group) {
                live.asked.push((group, asked));
            }
        }
        let gone = reaped && !group_exists(group);
        if gone || asked.elapsed() >= grace {
            // Gone or killed here, so a quit has nothing more to ask of this id, which may be
            // another group's from now on.
            live.groups.retain(|g| *g != group);
            live.asked.retain(|&(g, _)| g != group);
            if !gone {
                signal_group(group, libc::SIGKILL);
            }
            break;
        }
        drop(live);
        // Not past the grace, which a caller with a time of its own counts on.
        std::thread::sleep(pause.min(grace.saturating_sub(asked.elapsed())));
        pause = (pause * 2).min(Duration::from_millis(10));
    }
    // A killed leader ends at once. Polled, not waited for, as the wait would be under the lock,
    // which a quit's `stop_all` and the watchdog's need.
    while !reaped {
        reaped = !matches!(reap(child), Ok(None));
        if !reaped {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    error
}

/// How long [`stop_leader_first`] waits for a killed group to be gone. Killed, a process only
/// finishes the system call it's in, so this bounds a disk that hangs, or a container whose first
/// process never reaps what's left to it.
const KILLED_WAIT: Duration = Duration::from_secs(2);

/// [`stop`] for a git that changes worktrees: git itself is killed first, then the rest of its
/// group is asked to end and killed as ever, and nothing of the group is left when this returns
/// (up to [`KILLED_WAIT`]). Asked to end, or seeing the git it runs for the checkout end, `git
/// worktree add` starts to undo the worktree, its record first and then its folder. A big folder
/// takes longer than the grace, so the kill used to leave one that git no longer listed, which
/// nothing could tell from the user's own. Killed before it can start, git leaves the worktree
/// listed as unfinished, for the caller to remove once nothing writes there any more.
fn stop_leader_first(child: &mut Child, timeout: Duration, grace: Duration) -> io::Error {
    let group = group_of(child);
    let _ = child.kill();
    let error = stop(child, timeout, grace);
    let killed = Instant::now();
    while group.is_some_and(group_exists) && killed.elapsed() < KILLED_WAIT {
        std::thread::sleep(Duration::from_millis(5));
    }
    error
}

#[cfg(test)]
pub fn set_stop_grace(grace: Duration) {
    tests::GRACE.set(Some(grace));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_signal_during_a_hold_waits_for_the_last_to_go() {
        let mut holds = Holds {
            count: 0,
            pending: None,
            note: "renewing",
            forced: "lost",
            ending: "",
            unheld: "",
        };
        let t = Instant::now();
        assert_eq!(holds.defer(libc::SIGINT, t), Deferred::No, "nothing held: it ends at once");
        holds.count = 2;
        assert_eq!(holds.defer(libc::SIGINT, t), Deferred::First("renewing"), "said once");
        assert_eq!(holds.release(), None, "one hold left");
        assert_eq!(holds.release(), Some((libc::SIGINT, "")), "the first that came");
        assert_eq!(holds.defer(libc::SIGTERM, t), Deferred::No);
        // Passed on twice within a second: one keypress. A second after that ends it at once.
        holds.count = 1;
        assert_eq!(holds.defer(libc::SIGINT, t), Deferred::First("renewing"));
        let ms = |n| t + Duration::from_millis(n);
        assert_eq!(holds.defer(libc::SIGINT, ms(1)), Deferred::Same);
        assert_eq!(holds.defer(libc::SIGINT, ms(999)), Deferred::Same);
        assert_eq!(holds.defer(libc::SIGTERM, ms(1000)), Deferred::Forced("lost"));
        // What to say as it ends the command goes with the holds.
        holds.ending = "may have ended";
        assert_eq!(holds.release(), Some((libc::SIGINT, "may have ended")));
        assert_eq!(holds.ending, "");
    }

    thread_local! {
        /// The grace `stop` gives a helper this thread runs, in place of `STOP_GRACE`.
        pub(super) static GRACE: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    fn sh(script: &str, timeout: Duration) -> io::Result<Output> {
        run(Command::new("sh").args(["-c", script]), timeout)
    }

    #[test]
    fn returns_output_and_status() {
        let out = sh("echo out; echo err >&2; exit 3", Duration::from_secs(10)).unwrap();
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn stdin_is_empty_and_prompts_are_off() {
        // `cat` would wait on a terminal's stdin forever.
        let out = sh("cat; echo $GIT_TERMINAL_PROMPT$GH_PROMPT_DISABLED", Duration::from_secs(10))
            .unwrap();
        assert_eq!(out.stdout, b"01\n");
    }

    /// Re-run in a terminal of its own, as the test harness has none: there, the test can open
    /// /dev/tty and a program `run` starts can't.
    #[test]
    fn a_program_cannot_reach_the_terminal() {
        if std::env::var_os("TASKMAN_PROC_IN_PTY").is_some() {
            let ours = std::fs::OpenOptions::new().write(true).open("/dev/tty").is_ok();
            let probe = "test -e /dev/tty && : > /dev/tty && echo reachable";
            let out = sh(probe, Duration::from_secs(10)).unwrap();
            println!("ours={ours} theirs={}.", String::from_utf8_lossy(&out.stdout).trim());
            return;
        }
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let (mut m, mut s) = (-1, -1);
        // SAFETY: openpty writes two descriptors into `m` and `s`; the null name, termios and
        // window size are optional.
        let r = unsafe {
            libc::openpty(
                &mut m,
                &mut s,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(r, 0, "openpty: {}", io::Error::last_os_error());
        // SAFETY: openpty succeeded, so both are open descriptors that nothing else owns.
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        // SAFETY: sets a flag on a descriptor this test owns; it reads or writes no memory.
        unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "proc::tests::a_program_cannot_reach_the_terminal", "--nocapture"])
            .env("TASKMAN_PROC_IN_PTY", "1")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave));
        // SAFETY: the closure runs in the child between fork and exec; it allocates nothing and
        // calls only setsid and ioctl, which are async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                #[cfg_attr(
                    target_os = "macos",
                    expect(
                        clippy::cast_lossless,
                        reason = "TIOCSCTTY is a u32 on macOS and ioctl's request type on Linux, \
                                  where From would be a useless conversion"
                    )
                )]
                let request = libc::TIOCSCTTY as _;
                if libc::setsid() < 0 || libc::ioctl(0, request, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        // Our copies of the terminal's end closed, reading stops when the test's do (EIO).
        drop(cmd);
        let mut out = Vec::new();
        let _ = std::fs::File::from(master).read_to_end(&mut out);
        assert!(child.wait().unwrap().success());
        let out = String::from_utf8_lossy(&out);
        assert!(out.contains("ours=true theirs=."), "{out}");
    }

    /// A bounded run keeps the start of stderr and reads the rest, so the program writing it
    /// runs to its end; stdout is read whole.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_bounded_run_keeps_the_start_of_stderr_and_drains_it() {
        // One program writing both, which a closed stderr would end before its stdout.
        let mut cmd = Command::new("perl");
        cmd.args(["-e", "print STDERR 'x' x 4000000; print \"done\\n\""]);
        let o = run_bounded(&mut cmd, Duration::from_secs(30), None).unwrap();
        assert!(o.status.success());
        assert_eq!(o.stdout, b"done\n");
        assert_eq!(o.stderr, vec![b'x'; STDERR_KEPT]);
    }

    #[test]
    fn gives_up_and_stops_what_it_started() {
        let dir = crate::store::scratch::dir().join("proc");
        std::fs::create_dir_all(&dir).unwrap();
        let pids = dir.join("pids");
        let start = Instant::now();
        // The background sleep is the shell's child, as ssh is git's, and holds the pipes open.
        let script = format!("sleep 30 & echo $$ $! > '{}'; sleep 30", pids.display());
        let err = sh(&script, Duration::from_secs(1)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
        let pids: Vec<libc::pid_t> = std::fs::read_to_string(&pids)
            .unwrap()
            .split_whitespace()
            .map(|p| p.parse().unwrap())
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(pids.len(), 2);
        // Killed, the background sleep lingers only until its new parent reaps it.
        let gone = Instant::now() + Duration::from_secs(5);
        for pid in pids {
            // SAFETY: signal 0 sends nothing, only checks the process is there.
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(Instant::now() < gone, "{pid} is still running");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn a_descendant_holding_the_output_is_stopped_at_the_limit() {
        let start = Instant::now();
        // The shell is done at once, but what it left in the background still holds stdout.
        let err = sh("sleep 10 & echo ready", Duration::from_millis(300)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        // Well short of the sleep's 10 s; the rest is room for a busy machine, past the limit and
        // the grace `stop` gives before it kills.
        assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    }

    #[test]
    fn writes_all_the_input_to_a_slow_reader() {
        // More than a pipe holds, so the write has to wait for the reader.
        let input: Vec<u8> = (0..1u32 << 20).map(|i| (i % 251) as u8).collect();
        let cmd = &mut Command::new("sh");
        let out = run_with_input(
            cmd.args(["-c", "sleep 0.3; cat"]),
            input.clone(),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(out.status.success());
        assert!(out.stdout == input, "got {} of {} bytes", out.stdout.len(), input.len());
    }

    #[test]
    fn input_nobody_reads_is_stopped_at_the_limit() {
        let start = Instant::now();
        let cmd = &mut Command::new("sh");
        let err = run_with_input(
            cmd.args(["-c", "sleep 10"]),
            vec![b'x'; 1 << 20],
            Duration::from_millis(300),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        // Well short of the sleep's 10 s; the rest is room for a busy machine, past the limit and
        // the grace `stop` gives before it kills.
        assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
    }

    /// Waits for `pid` to end; false if it's still running after 5s. A zombie has ended: where
    /// PID 1 doesn't reap, nothing may.
    fn ends(pid: libc::pid_t) -> bool {
        let gone = Instant::now() + Duration::from_secs(5);
        let ended = || {
            // SAFETY: signal 0 sends nothing, only checks the process is there.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return true;
            }
            let ps = Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output();
            ps.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim_start().starts_with('Z'))
        };
        while !ended() {
            if Instant::now() >= gone {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// Where a test that calls `stop_all` runs it: in a process of its own (`alone`).
    const ALONE: &str = "TASKMAN_PROC_STOP_ALL";

    /// Runs `test` again in a process of its own, as `stop_all` stops every other test's programs
    /// too, with a scratch folder in `ALONE`, and returns what it printed.
    fn alone(test: &str) -> String {
        // One each: the tests that call it run at once.
        let name = test.rsplit("::").next().unwrap_or(test);
        let dir = crate::store::scratch::dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(ALONE, &dir)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// The pids `sh` wrote to `file`, once there are `n`.
    fn pids(file: &std::path::Path, n: usize) -> Vec<libc::pid_t> {
        let started = Instant::now() + Duration::from_secs(5);
        loop {
            let pids: Vec<libc::pid_t> = std::fs::read_to_string(file)
                .unwrap_or_default()
                .split_whitespace()
                .map(|p| p.parse().unwrap())
                .collect();
            if pids.len() >= n {
                return pids;
            }
            assert!(Instant::now() < started, "{} never had {n} pids", file.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn stop_all_ends_what_is_running_except_worktree_changes() {
        let Some(dir) = std::env::var_os(ALONE).map(std::path::PathBuf::from) else {
            let out = alone("proc::tests::stop_all_ends_what_is_running_except_worktree_changes");
            assert!(out.contains("stopped=true kept=true later=true"), "{out}");
            return;
        };
        let (pids_at, kept) = (dir.join("pids"), dir.join("kept"));
        // A helper with a child of its own, as gh's credential helper is, and a worktree change.
        let script = format!("sleep 60 & echo $$ $! > '{}'; sleep 60", pids_at.display());
        let helper = std::thread::spawn(move || sh(&script, Duration::from_secs(60)));
        let script = format!("sleep 0.5; echo done > '{}'", kept.display());
        let change = std::thread::spawn(move || {
            run_past_quit(Command::new("sh").args(["-c", &script]), Duration::from_secs(60))
        });
        let pids = pids(&pids_at, 2);
        stop_all();
        let stopped =
            pids.into_iter().all(ends) && helper.join().unwrap().is_ok_and(|o| !o.status.success());
        let kept = change.join().unwrap().is_ok_and(|o| o.status.success())
            && std::fs::read_to_string(&kept).is_ok_and(|k| k == "done\n");
        // One that would start once taskman is quitting doesn't.
        let later = sh("echo started", Duration::from_secs(60)).is_err();
        println!("stopped={stopped} kept={kept} later={later}");
    }

    /// git cleans up its lock files on SIGTERM, so a helper is asked to end before it's killed:
    /// one that ends then isn't killed, and one that doesn't is, after `STOP_GRACE`.
    #[test]
    fn stop_all_asks_before_it_kills() {
        let Some(dir) = std::env::var_os(ALONE).map(std::path::PathBuf::from) else {
            let out = alone("proc::tests::stop_all_asks_before_it_kills");
            assert!(out.contains("polite=term:true stubborn=term:true waited=true"), "{out}");
            return;
        };
        let start = |name: &str, on_term: &str| {
            let (pid, file) = (dir.join(format!("{name}.pid")), dir.join(name));
            let script = format!(
                "trap 'echo term > \"{}\"; {on_term}' TERM; echo $$ > '{}'; \
                 while :; do sleep 0.05; done",
                file.display(),
                pid.display()
            );
            let helper = std::thread::spawn(move || sh(&script, Duration::from_secs(60)));
            (pids(&pid, 1)[0], file, helper)
        };
        let (polite, polite_file, polite_helper) = start("polite", "exit 0");
        let (stubborn, stubborn_file, stubborn_helper) = start("stubborn", ":");
        let begun = Instant::now();
        stop_all();
        let waited = begun.elapsed();
        let ended = |pid, file: std::path::PathBuf, helper: std::thread::JoinHandle<_>| {
            let out: io::Result<Output> = helper.join().unwrap();
            let term = std::fs::read_to_string(file).unwrap_or_default();
            (ends(pid), term.trim().to_string(), out.is_ok_and(|o| o.status.success()))
        };
        let polite = ended(polite, polite_file, polite_helper);
        let stubborn = ended(stubborn, stubborn_file, stubborn_helper);
        assert!(polite.0 && stubborn.0, "polite {polite:?}, stubborn {stubborn:?}");
        let waited = waited >= STOP_GRACE && waited < Duration::from_secs(3);
        // The polite one exited 0 from its trap; the stubborn one was killed.
        println!(
            "polite={}:{} stubborn={}:{} waited={waited}",
            polite.1, polite.2, stubborn.1, !stubborn.2
        );
    }

    /// A helper still starting when taskman quits, past the fork and not yet exec'd: `stop_all`
    /// waits for it, so it doesn't go on to run with taskman gone and nothing to stop it.
    #[test]
    fn stop_all_waits_for_a_helper_still_starting() {
        let Some(dir) = std::env::var_os(ALONE).map(std::path::PathBuf::from) else {
            let out = alone("proc::tests::stop_all_waits_for_a_helper_still_starting");
            let pid: libc::pid_t = out
                .split_whitespace()
                .find_map(|w| w.strip_prefix("starting="))
                .and_then(|p| p.parse().ok())
                .unwrap_or_else(|| panic!("no pid in {out}"));
            // Left running, it leads a session of its own once `own_session` has run in it.
            let until = Instant::now() + Duration::from_secs(5);
            let survived = loop {
                // SAFETY: signal 0 sends nothing, only checks the process is there.
                if unsafe { libc::kill(pid, 0) } != 0 {
                    break false;
                }
                // SAFETY: getpgid only reads the process's group id.
                if unsafe { libc::getpgid(pid) } == pid {
                    break true;
                }
                assert!(Instant::now() < until, "{pid} neither ended nor started");
                std::thread::sleep(Duration::from_millis(5));
            };
            // SAFETY: sends a signal; no memory is involved.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            assert!(!survived, "the helper outlived taskman");
            return;
        };
        let started = dir.join("started");
        let file = std::fs::File::create(&started).unwrap();
        std::thread::spawn(move || {
            use std::os::fd::AsRawFd;
            let mut cmd = Command::new("sleep");
            cmd.arg("30");
            // Before `own_session`'s: a child descheduled between fork and exec, which `run`
            // hasn't heard back from.
            // SAFETY: the closure runs in the child between fork and exec; it allocates nothing
            // and calls only getpid, write and nanosleep, which are async-signal-safe.
            unsafe {
                cmd.pre_exec(move || {
                    let pid = libc::getpid();
                    let size = std::mem::size_of_val(&pid);
                    libc::write(file.as_raw_fd(), (&raw const pid).cast(), size);
                    let second = libc::timespec { tv_sec: 1, tv_nsec: 0 };
                    libc::nanosleep(&raw const second, std::ptr::null_mut());
                    Ok(())
                });
            }
            let _ = run(&mut cmd, Duration::from_secs(60));
        });
        let until = Instant::now() + Duration::from_secs(5);
        let pid = loop {
            if let Ok(b) = std::fs::read(&started)
                && let Ok(b) = <[u8; 4]>::try_from(b.as_slice())
            {
                break libc::pid_t::from_ne_bytes(b);
            }
            assert!(Instant::now() < until, "the helper never forked");
            std::thread::sleep(Duration::from_millis(5));
        };
        println!("starting={pid}");
        stop_all();
        // As taskman ends after `stop_all`: `run`'s thread doesn't outlive it.
        std::process::exit(0);
    }

    /// What a signal ending a command removes: the leftovers still held, not those dropped, and
    /// one being made when the signal came, once it's made. Then the signal ends the command.
    #[test]
    fn a_signal_removes_the_leftovers_still_held() {
        use std::os::unix::process::ExitStatusExt;
        let test = "proc::tests::a_signal_removes_the_leftovers_still_held";
        let Some(dir) = std::env::var_os(ALONE).map(std::path::PathBuf::from) else {
            // Not `alone`, which removes the folder before this could look in it.
            let dir = crate::store::scratch::dir().join("signal");
            std::fs::create_dir_all(&dir).unwrap();
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .env(ALONE, &dir)
                .output()
                .unwrap();
            let exists = |name: &str| dir.join(name).exists();
            let left = ["staged", "private", "making", "done"].map(|n| (n, exists(n)));
            let _ = std::fs::remove_dir_all(&dir);
            let printed = String::from_utf8_lossy(&out.stdout);
            assert_eq!(out.status.signal(), Some(libc::SIGTERM), "{printed}");
            let left: Vec<_> = left.into_iter().filter(|(_, e)| *e).map(|(n, _)| n).collect();
            assert_eq!(left, ["done"], "{printed}");
            return;
        };
        let (file, folder, done) = (dir.join("staged"), dir.join("private"), dir.join("done"));
        let _held = (
            Leftover::make(&file, || std::fs::write(&file, "new")).unwrap(),
            Leftover::make(&folder, || std::fs::create_dir_all(folder.join("inside"))).unwrap(),
        );
        drop(Leftover::make(&done, || std::fs::write(&done, "kept")).unwrap());
        stop_on_signals();
        // The signal comes before the file is made, and its removal waits for it.
        let making = dir.join("making");
        let _making = Leftover::make(&making, || {
            // SAFETY: sends a signal to this process; no memory is involved.
            unsafe { libc::kill(libc::getpid(), libc::SIGTERM) };
            std::fs::write(&making, "half")?;
            std::fs::write(&making, "all")
        })
        .unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("the signal didn't end the command");
    }

    /// A helper's process that ignores SIGTERM and holds none of its pipes, as a daemon a helper
    /// started would: its group's leader ends and is reaped at once, and the quit still kills it.
    #[test]
    fn stop_all_kills_what_ignores_it_away_from_the_pipes() {
        let Some(dir) = std::env::var_os(ALONE).map(std::path::PathBuf::from) else {
            let out = alone("proc::tests::stop_all_kills_what_ignores_it_away_from_the_pipes");
            assert!(out.contains("stray=gone"), "{out}");
            return;
        };
        let pid = dir.join("stray.pid");
        let script = format!(
            "sh -c 'trap \"\" TERM; echo $$ > \"{}\"; exec sleep 60' </dev/null >/dev/null 2>&1 & \
             wait",
            pid.display()
        );
        let helper = std::thread::spawn(move || sh(&script, Duration::from_secs(60)));
        let stray = pids(&pid, 1)[0];
        stop_all();
        let _ = helper.join();
        let gone = ends(stray);
        if !gone {
            // SAFETY: sends a signal; no memory is involved.
            unsafe { libc::kill(stray, libc::SIGKILL) };
        }
        println!("stray={}", if gone { "gone" } else { "left" });
    }

    /// The watchdog runs `stop_all` again while the quit's may still wait: what the first asked to
    /// end is still killed, though its group has left the live ones (its leader reaped, a stray
    /// left in it). Set up as the first leaves it, so nothing depends on timing.
    #[test]
    fn a_second_stop_all_still_kills_what_the_first_asked() {
        use std::os::unix::process::ExitStatusExt;
        if std::env::var_os(ALONE).is_none() {
            let out = alone("proc::tests::a_second_stop_all_still_kills_what_the_first_asked");
            assert!(out.contains("killed=true"), "{out}");
            return;
        }
        // A group of its own that ignores SIGTERM, which no `run` lists.
        let mut stray = own_session(Command::new("sh").args(["-c", "trap '' TERM; exec sleep 60"]))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let group = libc::pid_t::try_from(stray.id()).unwrap();
        {
            let mut live = live();
            live.stopped = true;
            live.asked.push((group, Instant::now()));
        }
        stop_all();
        // Unreaped until here, so the group's id was still its own.
        let until = Instant::now() + Duration::from_secs(5);
        let status = loop {
            match stray.try_wait().unwrap() {
                Some(status) => break Some(status),
                None if Instant::now() >= until => break None,
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        let _ = stray.kill();
        let killed = status.and_then(|s| s.signal()) == Some(libc::SIGKILL);
        println!("killed={killed}");
    }

    /// A helper at its time limit is asked to end before it's killed, as at a quit: a git fetch
    /// stopped then removes its ref locks. One that doesn't end is killed after the grace.
    #[test]
    fn a_helper_at_its_limit_is_asked_before_it_is_killed() {
        let dir = crate::store::scratch::dir().join("limit");
        std::fs::create_dir_all(&dir).unwrap();
        let start = |name: &str, on_term: &str| {
            let (pid, file) = (dir.join(format!("{name}.pid")), dir.join(name));
            let script = format!(
                "trap 'echo term > \"{}\"; {on_term}' TERM; echo $$ > '{}'; \
                 while :; do sleep 0.05; done",
                file.display(),
                pid.display()
            );
            let begun = Instant::now();
            // Time for a slow machine to start the shell, and for its trap to run.
            let helper = std::thread::spawn(move || {
                GRACE.set(Some(Duration::from_secs(2)));
                sh(&script, Duration::from_secs(3))
            });
            (pids(&pid, 1)[0], file, helper, begun)
        };
        let polite = start("polite", "exit 0");
        let stubborn = start("stubborn", ":");
        for (pid, file, helper, begun) in [polite, stubborn] {
            let err = helper.join().unwrap().unwrap_err();
            let took = begun.elapsed();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
            assert!(took < Duration::from_secs(10), "took {took:?}");
            assert!(ends(pid), "{pid} is still running");
            let term = std::fs::read_to_string(&file).unwrap_or_default();
            assert_eq!(term.trim(), "term", "{} wasn't asked to end", file.display());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The grace is a wait for the group to end, not a sleep: a helper that ends when asked at
    /// its limit doesn't cost the grace as well, which a hook's git calls would add up.
    #[test]
    fn a_helper_that_ends_when_asked_doesnt_take_the_grace() {
        GRACE.set(Some(Duration::from_secs(60)));
        let begun = Instant::now();
        let err = sh("exec sleep 60", Duration::from_millis(100)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let took = begun.elapsed();
        assert!(took < Duration::from_secs(20), "took {took:?}");
    }

    /// What's left of a group whose leader ended when asked is given the rest of the grace, then
    /// killed, and the group isn't kept for a quit to signal once that's done.
    #[test]
    fn what_a_helper_leaves_at_its_limit_is_killed_after_the_grace() {
        let dir = crate::store::scratch::dir().join("left");
        std::fs::create_dir_all(&dir).unwrap();
        let pid = dir.join("pid");
        // The leader ends on SIGTERM; what it started ignores it, with its output elsewhere.
        let script = format!(
            "(trap '' TERM; exec sleep 60) >/dev/null 2>&1 & echo $! > '{}'; \
             while :; do sleep 0.05; done",
            pid.display()
        );
        let helper = std::thread::spawn(move || {
            GRACE.set(Some(Duration::from_millis(300)));
            sh(&script, Duration::from_secs(2))
        });
        let stray = pids(&pid, 1)[0];
        // SAFETY: getpgid only reads the group of a process; it touches no memory of ours.
        let group = unsafe { libc::getpgid(stray) };
        let err = helper.join().unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(ends(stray), "{stray} is still running");
        let live = live();
        assert!(!live.groups.contains(&group), "{group} is still listed");
        assert!(!live.asked.iter().any(|&(g, _)| g == group), "{group} is still asked");
        drop(live);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A git changing a worktree is killed at its limit before it can see anything of its group
    /// end, so it never starts undoing its work; the rest is asked to end first, and is gone once
    /// the call returns.
    #[test]
    fn a_worktree_change_is_killed_before_what_it_started() {
        let dir = crate::store::scratch::dir().join("leader-first");
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.display();
        let script = format!(
            "trap 'touch \"{d}/undone\"; exit' TERM
             sh -c 'trap \"touch \\\"{d}/asked\\\"; exit\" TERM; echo $$ > \"{d}/pid\"; \
                    while :; do sleep 0.05; done'
             touch '{d}/undone'"
        );
        // Time for a slow machine to start the shells, and for the trap to run.
        set_stop_grace(Duration::from_secs(5));
        let err = run_past_quit(Command::new("sh").args(["-c", &script]), Duration::from_secs(3))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let pid = pids(&dir.join("pid"), 1)[0];
        // SAFETY: kill with signal 0 only checks the process; it touches no memory of ours.
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "{pid} is still there");
        assert!(dir.join("asked").exists(), "what it started wasn't asked to end");
        assert!(!dir.join("undone").exists(), "it saw what it started end");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_program_is_not_found() {
        let err =
            run(&mut Command::new("taskman-no-such-program"), Duration::from_secs(1)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
