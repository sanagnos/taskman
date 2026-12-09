//! Running the taskman binary in a pty, as in a terminal window, with state and config kept in a
//! scratch folder.
#![allow(dead_code, reason = "each test binary uses its own part of this")]

use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Held from opening a pty until taskman has its copy, so no other test's child inherits it before
/// it's close-on-exec: a leftover copy would keep the terminal open.
static SPAWN: Mutex<()> = Mutex::new(());

/// The taskman binary with its state and config in `dir`, and none of the environment that would
/// make it think it runs inside a session or change how it draws or notifies, so tests pass in any
/// shell: a test that wants NO_COLOR sets it. `spawn_in_pty` sets TERM. Its home is `dir/home`, and
/// `stub_tools` go first on PATH, so no test reaches the developer's own gh login, keychain or
/// desktop notifications.
pub fn taskman(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_taskman"));
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| {
            k.starts_with("TASKMAN_")
                || [
                    "TMUX",
                    // Where a tmux without -S looks: a test that runs tmux names its own.
                    "TMUX_TMPDIR",
                    "CLAUDECODE",
                    "NO_COLOR",
                    "COLORFGBG",
                    "COLORTERM",
                    // Which way a notification goes (`notify::ways`).
                    "SSH_CONNECTION",
                    "SSH_TTY",
                    "TERM_PROGRAM",
                    "KITTY_WINDOW_ID",
                    // What a tracker's connection trusts (`net::trusted`).
                    "SSL_CERT_FILE",
                    "SSL_CERT_DIR",
                ]
                .contains(&k)
        }) {
            cmd.env_remove(k);
        }
    }
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let path = format!(
        "{}:{}:{}",
        stub_tools(dir).display(),
        tmux_guard().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    in_scratch(&mut cmd, dir);
    cmd.env("XDG_STATE_HOME", dir.join("state"))
        .env("TASKMAN_CONFIG", dir.join("config.json"))
        .env("TASKMAN_NO_AUTOUPDATE", "1")
        // Not inside a background service the tests themselves run in, and not looking for one in
        // the developer's own home (`Systemd::runs_this_process`, `systemd::usual_unit`).
        .env("TASKMAN_TEST_CGROUP", "/dev/null")
        .env("TASKMAN_TEST_PASSWD_HOME", &home)
        // Where tmux falls back to for its socket folder, as taskman reckons it: not /tmp, where
        // the developer's own servers are.
        .env("TASKMAN_TEST_TMUX_TMP", dir.join("tmp"))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("PATH", path);
    cmd
}

/// Says, for the tests' tmux (`tmux_guard`) and for the end of the test (`end_processes_of`),
/// which test's scratch folder `cmd` runs for: `TASKMAN_TEST_SCRATCH`, and its real path.
pub fn in_scratch(cmd: &mut Command, dir: &Path) {
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    cmd.env("TASKMAN_TEST_SCRATCH", dir).env("TASKMAN_TEST_SCRATCH_REAL", real);
}

/// The folder of the tests' `tmux`, which `taskman` puts on PATH ahead of the real one: it passes
/// a call on to the next tmux on the PATH only when the server it would reach has its socket in
/// the test's scratch folder (`in_scratch`), by tmux's own rules: the last `-S`; else the last
/// `-L`'s label (no `/` in it) in `TMUX_TMPDIR`, which must be there, as tmux takes one that
/// isn't for /tmp, where the developer's own servers are; else `TMUX`, from a pane; else
/// `TMUX_TMPDIR`'s `default`. Folders by their real paths, as tmux takes them. It refuses any
/// other call, and one with an option it doesn't know, failing with 98 and noting it (`refusals`),
/// whether or not tmux is installed. Outside every scratch folder, so a folder removed while a
/// test's process runs on leaves it on the PATH, ahead of the real tmux, rather than lets the real
/// tmux be found; and named after its text, written once, so test processes, and worktrees that
/// share a target folder, never write over one that runs.
pub fn tmux_guard() -> &'static Path {
    static GUARD: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    GUARD.get_or_init(|| {
        // FNV-1a: the same for the same text on every run.
        let hash = TMUX_GUARD.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        });
        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let guard = tmp.join(format!("tmux-guard-{hash:016x}"));
        if !guard.join("tmux").exists() {
            use std::sync::atomic::AtomicUsize;
            static N: AtomicUsize = AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let part = tmp.join(format!("tmux-guard-{hash:016x}.{}.{n}", std::process::id()));
            std::fs::create_dir_all(part.join("refused")).unwrap();
            script(&part, "tmux", TMUX_GUARD);
            // Taken by the first to get there: one already there isn't written over.
            if std::fs::rename(&part, &guard).is_err() {
                let _ = std::fs::remove_dir_all(&part);
            }
        }
        assert!(guard.join("tmux").exists(), "no tests' tmux in {}", guard.display());
        guard
    })
}

/// Where the tests' tmux notes what it refused for the test in `dir`.
fn refused_file(dir: &Path) -> PathBuf {
    tmux_guard().join("refused").join(dir.file_name().unwrap_or_default())
}

/// What the tests' tmux refused for the test in `dir`, a line each, and for any process that
/// didn't say which test it ran for, which is a mistake in the tests (`in_scratch`).
pub fn refusals(dir: &Path) -> String {
    let mine = std::fs::read_to_string(refused_file(dir)).unwrap_or_default();
    let unknown = tmux_guard().join("refused/unknown");
    let unknown = std::fs::read_to_string(&unknown).unwrap_or_default();
    if unknown.is_empty() {
        return mine;
    }
    format!("{mine}for no test (remove refused/unknown once it's fixed):\n{unknown}")
}

/// Forgets what the tests' tmux refused for the test in `dir`: for a test of the refusals, and as
/// the folder is made, as an earlier run's test may have had its name.
pub fn forget_refusals(dir: &Path) {
    let _ = std::fs::remove_file(refused_file(dir));
}

/// Fails the test if the tests' tmux refused anything for it.
pub fn assert_no_refusals(dir: &Path) {
    let refused = refusals(dir);
    assert!(
        refused.is_empty(),
        "the tests' tmux refused calls that could reach another server:\n{refused}"
    );
}

const TMUX_GUARD: &str = r#"#!/bin/sh
# The tests' tmux (tests/common, `tmux_guard`): the next tmux on the PATH, only for a server in
# the test's scratch folder.
here=$(cd "${0%/*}" && pwd -P)
scratch=${TASKMAN_TEST_SCRATCH:-}
real_scratch=${TASKMAN_TEST_SCRATCH_REAL:-$scratch}
all="$*"
refuse() {
    name=${scratch##*/}
    printf '%s: tmux %s (TMUX=%s TMUX_TMPDIR=%s)\n' "$1" "$all" "${TMUX-}" "${TMUX_TMPDIR-}" \
        >> "$here/refused/${name:-unknown}"
    echo "the tests' tmux refused ($1): tmux $all" >&2
    exit 98
}
# Whether path $1 is in the test's scratch folder, as named.
under() {
    [ -n "$scratch" ] || return 1
    case "$1" in */../*|*/..|*/./*|*/.) return 1 ;; esac
    case "$1" in "$scratch"/*|"$real_scratch"/*) return 0 ;; esac
    return 1
}
# Whether folder $1 is in it by its real path, as tmux takes it; one that isn't there, by name.
really_under() {
    if [ -d "$1" ]; then
        real=$(cd "$1" && pwd -P) || return 1
        case "$real" in "$real_scratch"|"$real_scratch"/*) return 0 ;; esac
        return 1
    fi
    under "$1"
}
# tmux's options, as getopt reads them: bundled, `--` ending them, the last -S and -L winning.
sock= label= labelled=
options() {
    while [ $# -gt 0 ]; do
        case "$1" in
            --) shift; break ;;
            -?*) ;;
            *) break ;;
        esac
        word=${1#-}
        shift
        while [ -n "$word" ]; do
            c=${word%"${word#?}"}
            word=${word#?}
            case "$c" in
                [2CDdlNquUvV]) ;;
                [cfLST])
                    if [ -n "$word" ]; then
                        value=$word
                        word=
                    elif [ $# -gt 0 ]; then
                        value=$1
                        shift
                    else
                        refuse "-$c without its value"
                    fi
                    case "$c" in
                        S) sock=$value ;;
                        L) label=$value labelled=yes ;;
                    esac ;;
                *) refuse "an option it doesn't know: -$c" ;;
            esac
        done
    done
}
options "$@"
if [ "$all" = -V ]; then
    :
elif [ -n "$sock" ]; then
    under "$sock" || refuse "-S outside the test's folder"
    really_under "${sock%/*}" || refuse "-S outside the test's folder, by its real path"
else
    case "$label" in
        */*) refuse "a -L label with a /" ;;
    esac
    if [ -n "$labelled" ] && [ -z "$label" ]; then
        refuse "an empty -L label"
    fi
    if [ -z "$labelled" ] && [ -n "${TMUX:-}" ] && [ "${TMUX#,}" = "$TMUX" ]; then
        under "${TMUX%%,*}" || refuse "TMUX outside the test's folder"
    else
        under "${TMUX_TMPDIR:-}" || refuse "TMUX_TMPDIR outside the test's folder"
        [ -d "$TMUX_TMPDIR" ] || refuse "TMUX_TMPDIR isn't there, so tmux would use /tmp"
        really_under "$TMUX_TMPDIR" || refuse "TMUX_TMPDIR outside the test's folder, by its real path"
    fi
fi
# The next tmux on the PATH after this one (what's before it, as a test's own wrapper, runs this),
# or the first if this isn't on it; never one of these.
IFS=:
after=
for d in $PATH; do
    [ "$(cd "$d" 2>/dev/null && pwd -P)" = "$here" ] && after=yes
done
seen=
for d in $PATH; do
    real_d=$(cd "$d" 2>/dev/null && pwd -P) || continue
    if [ "$real_d" = "$here" ]; then
        seen=yes
        continue
    fi
    [ -z "$after" ] || [ -n "$seen" ] || continue
    [ -x "$d/tmux" ] && [ ! -d "$d/tmux" ] || continue
    case "${real_d##*/}" in tmux-guard-*) continue ;; esac
    exec "$d/tmux" "$@"
done
echo "tmux: not found" >&2
exit 127
"#;

/// `dir/bin`, where tests put the commands they stub, with gh, the keychain tools (`security`,
/// `secret-tool`) and systemd's (`systemctl`, `loginctl`, so no test reaches the machine's own
/// services) that fail saying they're stubbed, and the notification commands (`NOTIFIERS`),
/// which note their arguments in `dir/notified.<name>` (see `notified`), unless the test put its
/// own there first. Returns the folder, which `taskman` puts first on PATH.
pub fn stub_tools(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for name in ["gh", "security", "secret-tool", "systemctl", "loginctl"] {
        if !bin.join(name).exists() {
            script(
                &bin,
                name,
                "#!/bin/sh\necho \"$(basename \"$0\") is stubbed in the tests\" >&2\nexit 1\n",
            );
        }
    }
    for name in NOTIFIERS {
        if !bin.join(name).exists() {
            let log = dir.join(format!("notified.{name}"));
            let text = format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display());
            script(&bin, name, &text);
        }
    }
    bin
}

/// The commands taskman shows a desktop notification with, one of them per platform.
pub const NOTIFIERS: [&str; 4] =
    ["notify-send", "osascript", "terminal-notifier", "powershell.exe"];

/// The arguments of each notification command run in `dir`, a line per run. powershell.exe's
/// (WSL's) is a script, base64 in base64: the line is the text the script carries.
pub fn notified(dir: &Path) -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut out = String::new();
    for name in NOTIFIERS {
        let log = std::fs::read_to_string(dir.join(format!("notified.{name}"))).unwrap_or_default();
        for line in log.lines() {
            if name != "powershell.exe" {
                out.push_str(line);
            } else if let Some(script) = line.split(' ').next_back()
                && let Ok(utf16) = b64.decode(script)
            {
                let units: Vec<u16> =
                    utf16.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                let script = String::from_utf16_lossy(&units);
                let text =
                    script.split("FromBase64String('").nth(1).and_then(|s| s.split('\'').next());
                let text = text.and_then(|t| b64.decode(t).ok()).unwrap_or_default();
                out.push_str(&String::from_utf8_lossy(&text));
            }
            out.push('\n');
        }
    }
    out
}

/// Starts `cmd` in a new pty, as its controlling terminal. Returns it and the pty's master side,
/// which doesn't block.
pub fn spawn_in_pty(cmd: Command) -> (std::process::Child, std::fs::File) {
    spawn_in_pty_writing(cmd, None)
}

/// `spawn_in_pty`, with stdout going to `stdout` rather than the pty when given.
pub fn spawn_in_pty_writing(
    mut cmd: Command,
    stdout: Option<Stdio>,
) -> (std::process::Child, std::fs::File) {
    let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
    let (mut m, mut s) = (-1, -1);
    // SAFETY: openpty writes two descriptors into `m` and `s`; the null name, termios and window
    // size are optional.
    let r = unsafe {
        libc::openpty(
            &mut m,
            &mut s,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(r, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: openpty succeeded, so both are open descriptors that nothing else owns.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    let size = libc::winsize { ws_row: 40, ws_col: 160, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: TIOCSWINSZ reads one winsize, from `size`, which outlives the call.
    unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &size) };
    for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
        // SAFETY: sets a flag on descriptors this function owns; it reads or writes no memory.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: as above.
    unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    cmd.env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(stdout.unwrap_or_else(|| Stdio::from(slave.try_clone().unwrap())))
        .stderr(Stdio::from(slave));
    // Its own session with the pty as the controlling terminal, as in a terminal window.
    // SAFETY: the closure runs in the child between fork and exec; it allocates nothing and calls
    // only setsid and ioctl, which are async-signal-safe.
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
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    (cmd.spawn().unwrap(), std::fs::File::from(master))
}

/// Answers the terminal queries in taskman's output `out`, as a terminal would: crossterm waits on
/// them.
pub fn answer_queries(master: &mut std::fs::File, out: &[u8]) {
    if contains(out, b"\x1b[?u") {
        let _ = master.write_all(b"\x1b[?0u");
    }
    if contains(out, b"\x1b[c") {
        let _ = master.write_all(b"\x1b[?1;2c");
    }
    // Where the cursor is: ratatui asks as it clears the screen, after the editor.
    if contains(out, b"\x1b[6n") {
        let _ = master.write_all(b"\x1b[1;1R");
    }
}

/// As `answer_queries`, from a terminal with black text on white, which also says so when asked
/// (OSC 10 and 11), before the device attributes as a terminal does.
pub fn answer_as_light(master: &mut std::fs::File, out: &[u8]) {
    if contains(out, b"\x1b]10;?") {
        let _ = master.write_all(b"\x1b]10;rgb:0000/0000/0000\x07");
    }
    if contains(out, b"\x1b]11;?") {
        let _ = master.write_all(b"\x1b]11;rgb:ffff/ffff/ffff\x07");
    }
    answer_queries(master, out);
}

/// A stub CLI for sessions: writes its pid to `pid_file` and sleeps.
pub fn stub_cli(dir: &Path, pid_file: &Path) -> PathBuf {
    script(
        dir,
        "claude",
        &format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 300\n", pid_file.display()),
    )
}

pub fn scratch_dir(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "taskman-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    forget_refusals(&dir);
    dir
}

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Ends the test binary, saying where a test was, if it runs past its limit: a hung test would
/// otherwise hold CI until the job's timeout and print nothing, as captured output only shows once
/// a test ends.
pub struct Watchdog {
    step: Arc<Mutex<String>>,
    done: Arc<AtomicBool>,
}

impl Watchdog {
    /// `on_timeout` runs first, to stop what the test started and add what it knows.
    pub fn start(
        name: &'static str,
        limit: Duration,
        on_timeout: impl FnOnce() + Send + 'static,
    ) -> Self {
        let step = Arc::new(Mutex::new("starting".to_string()));
        let done = Arc::new(AtomicBool::new(false));
        let (s, d) = (step.clone(), done.clone());
        std::thread::spawn(move || {
            let until = Instant::now() + limit;
            while Instant::now() < until {
                if d.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let at = s.lock().map(|s| s.clone()).unwrap_or_default();
            // Straight to stderr: eprintln! would be captured with the test's output.
            let _ = writeln!(
                std::io::stderr(),
                "\n{name} still at \"{at}\" after {limit:?}; ending it"
            );
            on_timeout();
            std::process::exit(101);
        });
        Watchdog { step, done }
    }

    /// Says what the test does next, for the note.
    pub fn step(&self, what: &str) {
        if let Ok(mut s) = self.step.lock() {
            *s = what.to_string();
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
    }
}

// ---- the terminal, read on a thread ------------------------------------------------------------

/// What taskman's terminal shows (through the patched vt100, which keeps links), and every byte it
/// wrote there.
pub struct Terminal {
    pub parser: vt100::Parser,
    pub raw: Vec<u8>,
    /// The same output in a terminal that, as tmux 3.4 does, widens a character to two columns on
    /// U+FE0F without clearing the column it widens over: each U+FE0F moves the cursor on a column
    /// instead, so the character is drawn one column wide and the next is left as it was.
    pub tmux: vt100::Parser,
    /// The start of a U+FE0F the last read ended in, for the next.
    selector: Vec<u8>,
}

impl Terminal {
    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    fn process(&mut self, bytes: &[u8]) {
        self.raw.extend_from_slice(bytes);
        self.parser.process(bytes);
        const VS16: &[u8] = "\u{fe0f}".as_bytes();
        let bytes = std::mem::take(&mut self.selector).into_iter().chain(bytes.iter().copied());
        let mut out = Vec::new();
        let mut held = Vec::new();
        for b in bytes {
            held.push(b);
            if held == VS16 {
                out.extend_from_slice(b"\x1b[C");
                held.clear();
            } else if !VS16.starts_with(&held) {
                out.append(&mut held);
            }
        }
        self.selector = held;
        self.tmux.process(&out);
    }
}

/// How long a wait for the screen or a file gives up after: far past what any step takes, so only a
/// broken behaviour reaches it.
pub const WAIT: Duration = Duration::from_secs(15);

/// Waits up to `WAIT` for `done`; false if it never was. The caller says what it waited for, and
/// what it saw meanwhile, when it asserts.
#[must_use]
pub fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + WAIT;
    while !done() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Reads what's waiting on a pty's non-blocking master side into `out`: everything until nothing
/// is (WouldBlock) or the other side has closed (EIO, or 0 on macOS), reading again after a signal
/// cut a read short.
pub fn read_pty(master: &mut std::fs::File, out: &mut Vec<u8>) {
    let mut buf = [0u8; 4096];
    loop {
        match std::io::Read::read(master, &mut buf) {
            Ok(0) => return,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// taskman in a pty, its output read into a `Terminal` on a thread: the screen is always current,
/// terminal queries are answered, and taskman never blocks on output nobody reads (on macOS a
/// process can't finish exiting while it does). Dropping it kills taskman and the stub CLIs and
/// removes the scratch folder.
pub struct Tui {
    pub child: std::process::Child,
    pub dir: PathBuf,
    term: Arc<Mutex<Terminal>>,
    writer: std::fs::File,
    stop: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
    watchdog: Watchdog,
    /// Whether dropping it leaves the scratch folder (`leave_folder`).
    leave: bool,
    /// Whether taskman has been reaped, after which the watchdog doesn't signal its pid.
    reaped: Arc<AtomicBool>,
}

impl Tui {
    /// Starts `cmd` in a pty with a `limit` for the whole test, past which the test binary ends.
    pub fn start(name: &'static str, dir: &Path, cmd: Command, limit: Duration) -> Self {
        Self::start_with(name, dir, cmd, limit, || {})
    }

    /// As `start`, with `on_timeout` run first if the test goes past its limit: to let go of what
    /// holds taskman up, or to print what the test knows.
    pub fn start_with(
        name: &'static str,
        dir: &Path,
        cmd: Command,
        limit: Duration,
        on_timeout: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self::launch(name, dir, cmd, limit, on_timeout, answer_queries)
    }

    /// As `start`, in a terminal with a white background (`answer_as_light`).
    pub fn start_light(name: &'static str, dir: &Path, cmd: Command, limit: Duration) -> Self {
        Self::launch(name, dir, cmd, limit, || {}, answer_as_light)
    }

    fn launch(
        name: &'static str,
        dir: &Path,
        cmd: Command,
        limit: Duration,
        on_timeout: impl FnOnce() + Send + 'static,
        answer: fn(&mut std::fs::File, &[u8]),
    ) -> Self {
        let (child, master) = spawn_in_pty(cmd);
        let pid = child.id().cast_signed();
        let d = dir.to_path_buf();
        let reaped = Arc::new(AtomicBool::new(false));
        let gone = reaped.clone();
        let watchdog = Watchdog::start(name, limit, move || {
            on_timeout();
            // Once reaped, its pid may be another process's.
            if !gone.load(Ordering::Relaxed) {
                kill(pid);
            }
            stubs(&d).into_iter().for_each(|pid| kill_stub(&d, pid));
        });
        let term = Arc::new(Mutex::new(Terminal {
            parser: vt100::Parser::new(dim(40), dim(160), 1000),
            raw: Vec::new(),
            tmux: vt100::Parser::new(dim(40), dim(160), 1000),
            selector: Vec::new(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let writer = master.try_clone().unwrap();
        let reader = {
            let (term, stop, mut master) = (term.clone(), stop.clone(), master);
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                while !stop.load(Ordering::Relaxed) {
                    match std::io::Read::read(&mut master, &mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            answer(&mut master, &buf[..n]);
                            let mut t = term.lock().unwrap_or_else(|e| e.into_inner());
                            t.process(&buf[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        let reader = Some(reader);
        let dir = dir.to_path_buf();
        Tui { child, dir, term, writer, stop, reader, watchdog, leave: false, reaped }
    }

    /// Leaves the scratch folder when dropped, for whatever else runs there to remove: only with
    /// something that will (the supervisor's guard in tests/service.rs), or the folder is left.
    pub fn leave_folder(&mut self) {
        self.leave = true;
    }

    /// Says what the test does next, for the note if it goes past its limit.
    pub fn step(&self, what: &str) {
        self.watchdog.step(what);
    }

    /// Types `bytes` into taskman's terminal. The master side doesn't block, so a long send waits
    /// for taskman to read what's there, failing the test if it doesn't within `WAIT`.
    pub fn send(&mut self, mut bytes: &[u8]) {
        let until = Instant::now() + WAIT;
        while !bytes.is_empty() {
            match self.writer.write(bytes) {
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < until,
                        "taskman read none of its input for {WAIT:?}; the screen:\n{}",
                        self.text()
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("writing to taskman's terminal: {e}"),
            }
        }
    }

    /// Runs `f` on the terminal as it is now.
    pub fn with<T>(&self, f: impl FnOnce(&Terminal) -> T) -> T {
        f(&self.term.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The screen's text, a line a row.
    pub fn text(&self) -> String {
        self.with(|t| t.screen().contents())
    }

    /// Waits for `found` to find what it looks for on the screen, and returns it. Fails the test
    /// with `what` and the screen if it doesn't within `WAIT`.
    pub fn wait_for<T>(&self, what: &str, found: impl Fn(&vt100::Screen) -> Option<T>) -> T {
        let until = Instant::now() + WAIT;
        loop {
            if let Some(v) = self.with(|t| found(t.screen())) {
                return v;
            }
            assert!(
                Instant::now() < until,
                "{what}: not on screen after {WAIT:?}:\n{}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits for `text` on the screen and returns where it starts, as `find` does.
    pub fn wait_text(&self, text: &str) -> (u16, u16) {
        self.wait_for(text, |s| find(s, text))
    }

    /// Waits for `done`, which looks at something other than the screen (a file, a process).
    pub fn wait_until(&self, what: &str, done: impl FnMut() -> bool) {
        assert!(wait_until(done), "{what} after {WAIT:?}; the screen:\n{}", self.text());
    }

    /// Waits for taskman to end, and returns how it did.
    pub fn wait_exit(&mut self) -> std::process::ExitStatus {
        let until = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                self.reaped.store(true, Ordering::Relaxed);
                return status;
            }
            assert!(
                Instant::now() < until,
                "taskman was still running after {WAIT:?}:\n{}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Quits as a user would, `prefix q` and Enter, and waits for taskman to end: a binary that's
    /// killed writes no coverage profile.
    pub fn quit(&mut self) {
        self.send(b"\x01q");
        self.wait_text("Quit taskman?");
        self.send(b"\r");
        assert!(self.wait_exit().success());
    }

    /// Whether the terminal is in cooked mode, as a shell expects it: lines, echoed. Read through
    /// the master side, which reports the terminal's settings on Linux and macOS alike; macOS
    /// revokes the other side once taskman, which leads its session, has gone.
    pub fn cooked(&self) -> bool {
        // SAFETY: a termios is plain integers; tcgetattr fills it and it outlives the call.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: tcgetattr writes one termios, into `t`, which outlives the call.
        let r = unsafe { libc::tcgetattr(self.writer.as_raw_fd(), &mut t) };
        assert_eq!(r, 0, "tcgetattr: {}", std::io::Error::last_os_error());
        t.c_lflag & libc::ICANON != 0 && t.c_lflag & libc::ECHO != 0
    }

    /// Resizes the terminal, as dragging a window's edge does: taskman gets a SIGWINCH.
    pub fn resize(&self, rows: u16, cols: u16) {
        let mut t = self.term.lock().unwrap_or_else(|e| e.into_inner());
        t.parser.screen_mut().set_size(dim(rows), dim(cols));
        t.tmux.screen_mut().set_size(dim(rows), dim(cols));
        drop(t);
        let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: TIOCSWINSZ reads one winsize, from `size`, which outlives the call.
        let r = unsafe { libc::ioctl(self.writer.as_raw_fd(), libc::TIOCSWINSZ, &size) };
        assert_eq!(r, 0, "TIOCSWINSZ: {}", std::io::Error::last_os_error());
    }

    // Mouse reports in SGR encoding, as taskman turns on; `col` and `row` count from 0.

    pub fn press(&mut self, col: u16, row: u16) {
        self.send(format!("\x1b[<0;{};{}M", col + 1, row + 1).as_bytes());
    }

    pub fn drag(&mut self, col: u16, row: u16) {
        self.send(format!("\x1b[<32;{};{}M", col + 1, row + 1).as_bytes());
    }

    pub fn release(&mut self, col: u16, row: u16) {
        self.send(format!("\x1b[<0;{};{}m", col + 1, row + 1).as_bytes());
    }

    pub fn wheel(&mut self, up: bool, col: u16, row: u16) {
        self.send(
            format!("\x1b[<{};{};{}M", if up { 64 } else { 65 }, col + 1, row + 1).as_bytes(),
        );
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        // taskman first, while the reader still drains its output. Only while it runs: once
        // reaped (`wait_exit`), its pid may be another process's.
        if matches!(self.child.try_wait(), Ok(None)) {
            kill(self.child.id().cast_signed());
        }
        let _ = self.child.wait();
        self.reaped.store(true, Ordering::Relaxed);
        stubs(&self.dir).into_iter().for_each(|pid| kill_stub(&self.dir, pid));
        self.stop.store(true, Ordering::Relaxed);
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
        // What the test started is ended, then the folder removed if nothing of it runs on. A
        // test that failed leaves its folder, to look at.
        if !self.leave {
            let none_left = end_processes_of(&self.dir);
            if !std::thread::panicking() {
                assert_no_refusals(&self.dir);
                if none_left {
                    let _ = std::fs::remove_dir_all(&self.dir);
                }
            }
        }
    }
}

fn kill(pid: i32) {
    if pid > 0 {
        // SAFETY: sends a signal; no memory is involved.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// Kills `pid`, read from a stub's pid file in `dir`, if it's still a process of the test's: by
/// then it may have ended, and its pid be another process's. On Linux, only one started for the
/// test (`ours`); elsewhere, as it is.
fn kill_stub(dir: &Path, pid: i32) {
    #[cfg(target_os = "linux")]
    {
        let Some(fd) = u32::try_from(pid).ok().and_then(pidfd) else { return };
        if ours(dir, pid.cast_unsigned()) {
            pidfd_signal(&fd, libc::SIGKILL);
        }
    }
    #[cfg(not(target_os = "linux"))]
    kill(pid);
}

/// Whether process `pid` was started for the test in `dir`: its environment names the folder
/// (`in_scratch`, `taskman`'s state folder, or the folder's `tmux` as tmux's).
#[cfg(target_os = "linux")]
fn ours(dir: &Path, pid: u32) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let marks: Vec<Vec<u8>> = [
        ("TASKMAN_TEST_SCRATCH=", dir.to_path_buf()),
        ("XDG_STATE_HOME=", dir.join("state")),
        ("TMUX_TMPDIR=", dir.join("tmux")),
    ]
    .iter()
    .map(|(k, v)| [k.as_bytes(), v.as_os_str().as_bytes()].concat())
    .collect();
    let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    env.split(|&b| b == 0).any(|v| marks.iter().any(|m| v == m.as_slice()))
}

/// Ends every process started for the test in `dir` (`ours`) that's still running, as the test
/// ends: one left behind by a supervisor, a tmux server, a pane, a tmux call in flight, which
/// would run on with the folder gone. Whether none is left, so the folder can be removed: not
/// when it can't tell (/proc another pid namespace's, as in a sandbox that didn't mount its own).
/// Elsewhere than Linux, it can't look: true.
pub fn end_processes_of(dir: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        // In rounds: one ended may have started another meanwhile (a stub's loop).
        for _ in 0..5 {
            let Some(found) = processes_of(dir) else { return false };
            if found.is_empty() {
                return true;
            }
            // All asked at once, then a wait for all: a stopped one acts on SIGTERM once it goes on.
            for (_, fd) in &found {
                pidfd_signal(fd, libc::SIGTERM);
                pidfd_signal(fd, libc::SIGCONT);
            }
            let until = Instant::now() + Duration::from_secs(5);
            for (_, fd) in &found {
                if !pidfd_ended(fd, until.saturating_duration_since(Instant::now())) {
                    pidfd_signal(fd, libc::SIGKILL);
                }
            }
            for (_, fd) in &found {
                pidfd_ended(fd, Duration::from_secs(5));
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        true
    }
}

/// The processes started for the test in `dir` (`ours`), each with a pidfd taken before its
/// environment was read, so a signal through it reaches the process read. None when /proc isn't
/// this process's pid namespace's, where its pids would name other processes than pidfd_open's.
#[cfg(target_os = "linux")]
pub fn processes_of(dir: &Path) -> Option<Vec<(u32, OwnedFd)>> {
    let me = std::fs::read_link("/proc/self").ok()?;
    if me.to_str()? != std::process::id().to_string() {
        return None;
    }
    // Without pidfds (Linux before 5.3, a seccomp filter), none would be found: it can't tell.
    pidfd(std::process::id())?;
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|p| p.parse::<u32>().ok()) else {
            continue;
        };
        if pid == std::process::id() {
            continue;
        }
        let Some(fd) = pidfd(pid) else { continue };
        if ours(dir, pid) {
            found.push((pid, fd));
        }
    }
    Some(found)
}

/// A pidfd for `pid`: for a child, before anything waits for it, so the pid is still its.
#[cfg(target_os = "linux")]
pub fn pidfd(pid: u32) -> Option<OwnedFd> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: pidfd_open takes a pid and flags, reads no memory, and returns a new descriptor or
    // -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) };
    // SAFETY: a descriptor pidfd_open just made, owned by nothing else.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(i32::try_from(fd).unwrap()) })
}

/// Sends `signal` to the process behind the pidfd `fd`; whether it was sent.
#[cfg(target_os = "linux")]
pub fn pidfd_signal(fd: &OwnedFd, signal: libc::c_int) -> bool {
    let info = std::ptr::null::<libc::siginfo_t>();
    // SAFETY: pidfd_send_signal reads the descriptor; `info` is null, so it reads no memory.
    unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, info, 0u32) == 0 }
}

/// Whether the process behind the pidfd `fd` has ended, or ends within `limit`: the pidfd is
/// readable once it has, reaped or not.
#[cfg(target_os = "linux")]
pub fn pidfd_ended(fd: &OwnedFd, limit: Duration) -> bool {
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

/// A screen dimension for vt100, which takes none that is zero.
pub fn dim(n: u16) -> std::num::NonZeroU16 {
    std::num::NonZeroU16::new(n).expect("a screen size that isn't zero")
}

/// A screen's rows and columns as plain numbers.
pub fn size(screen: &vt100::Screen) -> (u16, u16) {
    let (rows, cols) = screen.size();
    (rows.get(), cols.get())
}

/// Where `text` starts on the screen: its column and row.
pub fn find(screen: &vt100::Screen, text: &str) -> Option<(u16, u16)> {
    let (rows, cols) = size(screen);
    (0..rows).find_map(|row| {
        // A cell a character a column wide each, so a column is a character.
        let cell = |col| {
            screen
                .cell(row, col)
                .map(vt100::Cell::contents)
                .filter(|c| !c.is_empty())
                .unwrap_or(" ")
        };
        let line: String = (0..cols).map(cell).collect();
        let at = line.find(text)?;
        Some((u16::try_from(line[..at].chars().count()).unwrap(), row))
    })
}

/// The text of the highlighted (reversed) cells, a line a row: what a selection shows.
pub fn highlighted(screen: &vt100::Screen) -> String {
    let (rows, cols) = size(screen);
    let lines: Vec<String> = (0..rows)
        .filter_map(|row| {
            let cells: String = (0..cols)
                .filter_map(|col| screen.cell(row, col).filter(|c| c.inverse()))
                .map(|c| {
                    if c.contents().is_empty() { " ".to_string() } else { c.contents().to_string() }
                })
                .collect();
            (!cells.is_empty()).then(|| cells.trim_end().to_string())
        })
        .collect();
    lines.join("\n")
}

/// Writes executable `dir/name` with `text`, through a child process: a process another test
/// starts meanwhile would inherit a file this one had open to write, and running the script
/// would then fail ("Text file busy"), as for `cp` in tests/uninstall.rs.
pub fn script(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(r#"cat > "$1.tmp" && chmod 755 "$1.tmp" && mv "$1.tmp" "$1""#)
        .arg("sh")
        .arg(&path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success(), "couldn't write {}", path.display());
    path
}

// ---- a project, and stubs for what taskman runs ------------------------------------------------

/// Project `acme` in `dir/repo` with a Local files ticket for each of `keys`, in tickets.json in
/// that order. Returns the repo.
pub fn project(dir: &Path, keys: &[&str]) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join("workplan/todo")).unwrap();
    for key in keys {
        std::fs::write(
            repo.join(format!("workplan/todo/{key}-test.md")),
            format!("# {key} test\n"),
        )
        .unwrap();
    }
    let state = dir.join("state/taskman");
    std::fs::create_dir_all(&state).unwrap();
    let tickets: Vec<_> =
        keys.iter().map(|k| serde_json::json!({"key": k, "repo": repo, "cwd": repo})).collect();
    let saved = serde_json::json!({
        "projects": [{"name": "acme", "repo": repo, "tracker": {"provider": "local", "site": "workplan", "key": "ENG"}}],
        "tickets": tickets,
    });
    std::fs::write(state.join("tickets.json"), saved.to_string()).unwrap();
    repo
}

/// The scripted CLI the sessions run (`TASKMAN_CLAUDE`). The session's pty stays in cooked mode, so
/// the kernel turns a ctrl+c or ctrl+z that reaches it into SIGINT or SIGTSTP, which it notes. In
/// `dir`, for each ticket: `<KEY>.cwd` (the real path of the folder it runs in), `<KEY>.pid`,
/// `<KEY>.signals` (one per line; SIGHUP and SIGTERM end it), `<KEY>.input` (each line typed) and
/// `<KEY>.ticks` (how far `stream` got). Lines typed:
///
/// - `lines N` prints `line 001` to `line N`, then `printed N`
/// - `emoji N` prints N rows, `row 001 ⚠️ ✅ ❌ end` with the warning sign's emoji selector (U+FE0F)
///   on odd rows and without it on even ones, then `printed N`
/// - `box N` prints N rows of `─`, as the edge of a box
/// - `warnings N` goes back up over the N rows above the line it was typed on, as a CLI redrawing
///   its box does, and prints `row 001 ⚠️ ⚠️ ... end` with eight warning signs, each with U+FE0F,
///   over them, then `printed N` over the line typed
/// - `stream` prints `tick 0001`, `tick 0002`... every 20ms
/// - `panic` prints `half-drawn` and `$TASKMAN_TEST_PANIC` in one write, which makes a debug
///   build's reader panic after it has processed the first
/// - `styled` prints `bold red` in bold red and `underlined on green` underlined on green
/// - `colour` asks the terminal for its background (OSC 11) and prints `colour ` and the reply,
///   without its escapes
/// - anything else is answered with `got: <line>`
///
/// With `TASKMAN_TEST_SESSION_START=1` in taskman's environment, which its sessions inherit, the
/// stub first reports its start as Claude Code's SessionStart hook would, through the `taskman
/// hook idle` the session's settings name, so the start can be told up. Tests only: taskman never
/// sets it.
pub fn stub_session(dir: &Path) -> PathBuf {
    let text = r#"#!/bin/sh
f="DIR/$TASKMAN_TICKET"
pwd -P > "$f.cwd"
echo $$ > "$f.pid"
trap 'echo INT >> "$f.signals"' INT
trap 'echo TSTP >> "$f.signals"' TSTP
stop() { echo $1 >> "$f.signals"; [ -s "$f.stream.pid" ] && kill $(cat "$f.stream.pid"); exit 0; }
trap 'stop HUP' HUP
trap 'stop TERM' TERM
echo "stub ready for $TASKMAN_TICKET"
if [ "$TASKMAN_TEST_SESSION_START" = 1 ]; then
  start='{"hook_event_name":"SessionStart","session_id":"sid-%s"}'
  printf "$start" "$TASKMAN_TICKET" | taskman hook idle
fi
fails=0
while :; do
  # A trapped signal ends a read early; only a run of failures is the terminal gone.
  if ! IFS= read -r line; then
    fails=$((fails + 1)); [ $fails -gt 100 ] && exit 1; continue
  fi
  fails=0
  printf '%s\n' "$line" >> "$f.input"
  case "$line" in
    "lines "*)
      i=1; n=${line#lines }
      while [ $i -le $n ]; do printf 'line %03d\n' $i; i=$((i + 1)); done
      echo "printed $n";;
    "emoji "*)
      i=1; n=${line#emoji }
      while [ $i -le $n ]; do
        if [ $((i % 2)) -eq 1 ]; then printf 'row %03d \342\232\240\357\270\217 \342\234\205 \342\235\214 end\n' $i
        else printf 'row %03d \342\232\240 \342\234\205 \342\235\214 end\n' $i; fi
        i=$((i + 1))
      done
      echo "printed $n";;
    "box "*)
      i=1; n=${line#box }; edge='────────────────────────────────────────────────────────────'
      while [ $i -le $n ]; do printf '%s\n' "$edge"; i=$((i + 1)); done;;
    "warnings "*)
      i=1; n=${line#warnings }; w='\342\232\240\357\270\217'; ws="$w $w $w $w $w $w $w $w"
      printf '\033[%dA' $((n + 1))
      while [ $i -le $n ]; do printf "row %03d $ws end\033[K\n" $i; i=$((i + 1)); done
      printf '\033[Kprinted %s\n' "$n";;
    stream)
      (i=1; while printf 'tick %04d\n' $i; do echo $i > "$f.ticks"; i=$((i + 1)); sleep 0.02; done) &
      echo $! > "$f.stream.pid";;
    panic) printf 'half-drawn %s\n' "$TASKMAN_TEST_PANIC";;
    styled) printf '\033[1;31mbold red\033[0m \033[4;42munderlined on green\033[0m\n';;
    colour)
      stty -icanon -echo min 0 time 20
      printf '\033]11;?\007'
      reply=$(dd bs=64 count=1 2>/dev/null | tr -d '\033\007')
      stty icanon echo
      echo "colour $reply";;
    *) echo "got: $line";;
  esac
done
"#;
    script(dir, "claude", &text.replace("DIR", &dir.display().to_string()))
}

/// The pids the stub sessions in `dir` wrote.
pub fn stubs(dir: &Path) -> Vec<i32> {
    let files = std::fs::read_dir(dir).into_iter().flatten().flatten();
    files
        .filter(|e| e.path().extension().is_some_and(|x| x == "pid"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok()?.trim().parse().ok())
        .collect()
}

/// What stub session `key` in `dir` wrote to its file `<key>.<what>`.
pub fn stub_file(dir: &Path, key: &str, what: &str) -> String {
    std::fs::read_to_string(dir.join(format!("{key}.{what}"))).unwrap_or_default()
}

/// Commands taskman may run that would reach the desktop, as stubs in `dir/bin`: every clipboard
/// command taskman tries writes what it's given to `dir/clipboard.<name>`, and the browser does
/// nothing. Returns the folder, which `taskman` puts first on PATH.
pub fn stub_desktop(dir: &Path) -> PathBuf {
    let bin = stub_tools(dir);
    for name in ["pbcopy", "clip.exe", "wl-copy", "xclip", "xsel"] {
        // Whole or not at all: a test may read it as it's written.
        let d = dir.display();
        script(
            &bin,
            name,
            &format!(
                "#!/bin/sh\ncat > '{d}/copying.{name}' && mv '{d}/copying.{name}' '{d}/clipboard.{name}'\n"
            ),
        );
    }
    script(&bin, "browser", "#!/bin/sh\n");
    bin
}

/// What the last copy put on the clipboard, if anything has. clip.exe (on WSL) is given UTF-16LE.
pub fn clipboard(dir: &Path) -> Option<String> {
    let files = std::fs::read_dir(dir).ok()?.flatten();
    let newest = files
        .filter(|e| e.file_name().to_string_lossy().starts_with("clipboard."))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())?;
    let bytes = std::fs::read(newest.path()).ok()?;
    Some(if newest.file_name() == "clipboard.clip.exe" {
        let units: Vec<u16> =
            bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// taskman with the stub session and desktop, on the project in `dir`.
pub fn stubbed(dir: &Path) -> Command {
    let bin = stub_desktop(dir);
    let mut cmd = taskman(dir);
    cmd.env("TASKMAN_CLAUDE", stub_session(dir))
        .env("BROWSER", bin.join("browser"))
        // So Linux without a desktop still has a clipboard command (the stub xclip) to try.
        .env("DISPLAY", ":99")
        .env_remove("WAYLAND_DISPLAY");
    cmd
}

// ---- git repositories, and a git the tests can hold up ------------------------------------------

/// Runs `script` in `cwd` with git set up as the tests need it.
pub fn sh(cwd: &Path, script: &str) {
    let ok = Command::new("sh")
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .status()
        .unwrap()
        .success();
    assert!(ok, "{script}");
}

/// A project `acme` in `dir` with an origin and one commit on main, pushed. Returns its folder.
pub fn acme(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("acme");
    sh(dir, "git init -q --bare -b main origin.git && git clone -q origin.git acme 2>/dev/null");
    sh(
        &repo,
        "git commit -q --allow-empty -m one && git push -q origin main && git remote set-head origin main",
    );
    repo
}

/// A git in `dir/bin` that waits at `worktree remove FOLDER` until the test writes
/// `dir/release-FOLDER`, after touching `dir/removing-FOLDER`, in the folder `taskman` puts first
/// on PATH.
pub fn slow_git(dir: &Path) {
    let real_git = Command::new("sh").args(["-c", "command -v git"]).output().unwrap();
    let real_git = String::from_utf8_lossy(&real_git.stdout).trim().to_string();
    let bin = stub_tools(dir);
    let shim = format!(
        "#!/bin/sh\ncase \"$*\" in *'worktree remove'*)\n  eval last=\\${{$#}}; f=$(basename \"$last\")\n  \
         touch '{d}/removing-'$f; i=0\n  while [ ! -e '{d}/release-'$f ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done;;\n\
         esac\nexec '{real_git}' \"$@\"\n",
        d = dir.display()
    );
    script(&bin, "git", &shim);
}

/// A git in `dir/bin` that makes the worktree at `worktree add` and touches `dir/added-FOLDER`,
/// then waits until the test writes `dir/release-FOLDER` before it returns: the worktree is made
/// and taskman hasn't heard yet.
pub fn slow_added_git(dir: &Path) {
    let real_git = Command::new("sh").args(["-c", "command -v git"]).output().unwrap();
    let real_git = String::from_utf8_lossy(&real_git.stdout).trim().to_string();
    let bin = stub_tools(dir);
    let shim = format!(
        "#!/bin/sh\ncase \"$*\" in *'worktree add'*)\n  eval folder=\\${{$(($# - 1))}}; f=$(basename \"$folder\")\n  \
         '{real_git}' \"$@\"; s=$?; touch '{d}/added-'$f; i=0\n  \
         while [ ! -e '{d}/release-'$f ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done; exit $s;;\n\
         esac\nexec '{real_git}' \"$@\"\n",
        d = dir.display()
    );
    script(&bin, "git", &shim);
}

/// A git in `dir/bin` that waits at `worktree add` until the test writes `dir/release-FOLDER`,
/// after touching `dir/adding-FOLDER`, and touches `dir/added-FOLDER` once the worktree is made, in
/// the folder `taskman` puts first on PATH.
pub fn slow_add_git(dir: &Path) {
    let real_git = Command::new("sh").args(["-c", "command -v git"]).output().unwrap();
    let real_git = String::from_utf8_lossy(&real_git.stdout).trim().to_string();
    let bin = stub_tools(dir);
    // `worktree add ... FOLDER START`: the folder is the argument before the last.
    let shim = format!(
        "#!/bin/sh\ncase \"$*\" in *'worktree add'*)\n  eval folder=\\${{$(($# - 1))}}; f=$(basename \"$folder\")\n  \
         touch '{d}/adding-'$f; i=0\n  while [ ! -e '{d}/release-'$f ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done\n  \
         '{real_git}' \"$@\"; s=$?; touch '{d}/added-'$f; exit $s;;\nesac\nexec '{real_git}' \"$@\"\n",
        d = dir.display()
    );
    script(&bin, "git", &shim);
}
