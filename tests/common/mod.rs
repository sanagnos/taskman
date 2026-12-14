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
/// desktop notifications; with `CLAUDE_CONFIG_DIR` and `CODEX_HOME` gone, the CLIs' settings
/// folders are in that home too.
pub fn taskman(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_taskman"));
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| {
            k.starts_with("TASKMAN_")
                || [
                    "TMUX",
                    // Where tmux looks for its socket folder: a test that runs tmux names its own.
                    "TMUX_TMPDIR",
                    "CLAUDECODE",
                    // The CLIs' settings folders, so theirs are in the test's home
                    // (`Cli::home`): a test that wants another sets it.
                    "CLAUDE_CONFIG_DIR",
                    "CODEX_HOME",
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
                    // Where zsh, the service's shell perhaps, reads its login file
                    // (`store::login_file`).
                    "ZDOTDIR",
                ]
                .contains(&k)
        }) {
            cmd.env_remove(k);
        }
    }
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let path =
        format!("{}:{}", stub_tools(dir).display(), std::env::var("PATH").unwrap_or_default());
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
        // The temporary folders the sessions it starts share, which a sandboxed start makes a
        // `claude-UID` folder in (`sandbox::temp::shared`): not the developer's own.
        .env("TMPDIR", &tmp)
        .env("CLAUDE_CODE_TMPDIR", &tmp)
        // Where a sandboxed start makes its temporary folders' root: not /tmp itself.
        .env("TASKMAN_TEST_SANDBOX_TMP", sandbox_tmp(dir))
        .env("PATH", path);
    cmd
}

/// The folder a sandboxed start in the test at `dir` makes its temporary folders' root in
/// (`sandbox::temp::parent`). Short, as the session's folder must be (`SESSION_PATH_MAX`), which
/// a folder in the test's own is not, so in /tmp, named from `dir`. Not made here: a test that
/// starts a sandboxed session makes it with `SandboxTmp::make`, which takes it away again. A
/// sandboxed start in a test that didn't would make it itself (`ready_root`), and a test that's
/// killed (a time limit, the watchdog) leaves it: a few empty or closed folders, each named for a
/// run of its own, which nothing reuses.
pub fn sandbox_tmp(dir: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    dir.hash(&mut hasher);
    // `t` and five base-36 digits: 6 characters leave a session's folder 63 long with a 10-digit
    // uid (SSSD's and AD's id mapping give those), and 60 million names.
    let mut n = hasher.finish();
    let mut name = String::from("t");
    for _ in 0..5 {
        name.push(char::from_digit((n % 36) as u32, 36).unwrap());
        n /= 36;
    }
    PathBuf::from("/tmp").join(name)
}

/// `sandbox_tmp`'s folder for the test at `dir`, made; taken away, with all in it, when dropped.
pub struct SandboxTmp(pub PathBuf);

impl SandboxTmp {
    pub fn make(dir: &Path) -> SandboxTmp {
        use std::os::unix::fs::DirBuilderExt;
        let path = sandbox_tmp(dir);
        // A session's folder's path as taskman makes it (`sandbox::temp`): taskman-UID-HEX in
        // this folder, HEX in that.
        // SAFETY: getuid reads no memory and can't fail.
        let uid = unsafe { libc::getuid() };
        let length = format!("{}/taskman-{uid}-", path.display()).len() + 16 + 1 + 16;
        assert!(length <= 64, "{} is too long for a session's folder", path.display());
        std::fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        SandboxTmp(path)
    }
}

impl Drop for SandboxTmp {
    fn drop(&mut self) {
        // A root is closed to listing (mode 300): opened up first, or it can't be emptied.
        let _ = std::process::Command::new("chmod").arg("-R").arg("u+rwx").arg(&self.0).status();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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

/// A test's folder in the temporary folder, removed when the test ends however it ends: a run of
/// the tests leaves nothing there (CI checks), a copy of the binary included. A failed test's is
/// kept, and said where, for a look at what it held; except on CI, where nobody can look and a
/// rerun that passes would leave it behind. Declare it before what runs in it (a `Tui`, a
/// service), so they're stopped first. A test a `Watchdog` ends drops none: the watchdog sees to
/// them (`timed_out`).
pub struct Scratch(PathBuf);

/// Folders `keep` was asked to leave.
static KEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The scratch folders of the tests under way, for a watchdog to see to as it ends the process.
static LIVE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// A lock that a test that failed holding it doesn't poison for the others.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Leaves `dir`, a scratch folder, when its test ends, saying `why`: for one a process still runs
/// in, which the folder's removal would leave with nowhere to write.
pub fn keep(dir: &Path, why: &str) {
    let _ = writeln!(std::io::stderr(), "kept {} ({why})", dir.display());
    lock(&KEPT).push(dir.to_path_buf());
}

/// The scratch folders of a process a watchdog is ending, which drops none, after `on_timeout`
/// stopped what ran in them: removed on CI, where the test's rerun passing would leave them
/// behind, and kept and said where elsewhere, as a failed test's are. Those `keep` was asked to
/// leave stay either way.
fn timed_out() {
    let kept = lock(&KEPT).clone();
    for dir in lock(&LIVE).iter().filter(|d| !kept.contains(d)) {
        if std::env::var_os("CI").is_some() {
            let _ = std::fs::remove_dir_all(dir);
        } else {
            let _ = writeln!(std::io::stderr(), "kept {} for a look", dir.display());
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        lock(&LIVE).retain(|d| *d != self.0);
        if lock(&KEPT).contains(&self.0) {
            return;
        }
        if std::thread::panicking() && std::env::var_os("CI").is_none() {
            // eprintln!, captured, shows with the test's failure.
            eprintln!("kept {} for a look at what the failed test left", self.0.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Scratch {
    /// The folder by its real path, as git reports one: macOS's temporary folder is behind a link.
    /// Kept a `Scratch`, as `scratch_dir(..).canonicalize()` would remove the folder at once.
    pub fn canonical(mut self) -> Self {
        let real = self.0.canonicalize().unwrap();
        for d in lock(&LIVE).iter_mut().filter(|d| **d == self.0) {
            d.clone_from(&real);
        }
        self.0 = real;
        self
    }
}

impl std::ops::Deref for Scratch {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for Scratch {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

pub fn scratch_dir(name: &str) -> Scratch {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "taskman-{name}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    lock(&LIVE).push(dir.clone());
    Scratch(dir)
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
    /// `on_timeout` runs first, to stop what the test started and add what it knows; then the
    /// scratch folders are seen to (`timed_out`), as the process ends without dropping them.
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
            timed_out();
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
        let watchdog = Watchdog::start(name, limit, move || {
            on_timeout();
            kill(pid);
            stubs(&d).into_iter().for_each(kill);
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
        Tui { child, dir: dir.to_path_buf(), term, writer, stop, reader: Some(reader), watchdog }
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
        // taskman first, while the reader still drains its output.
        kill(self.child.id().cast_signed());
        let _ = self.child.wait();
        stubs(&self.dir).into_iter().for_each(kill);
        self.stop.store(true, Ordering::Relaxed);
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
        // The folder is the test's `Scratch`, which removes it: kept if the test failed.
    }
}

fn kill(pid: i32) {
    if pid > 0 {
        // SAFETY: sends a signal; no memory is involved.
        unsafe { libc::kill(pid, libc::SIGKILL) };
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

/// Shell functions for a fake service manager: `serve` starts a stand-in for the service's
/// taskman, as taskman tells it (a process started with `--service-pane` that holds the state
/// folder's lock, its pid written in it), and returns once it holds it; `unserve` ends it. The
/// stand-in lives while `fake/serving` is there, 30 seconds at most. None starts while another
/// process holds the lock (the supervisor waits for it), nor while `fake/no-serve` is there.
pub fn fake_service_taskman(fake: &Path, state: &Path) -> String {
    let hold = "open(my $f, \"+>>\", \"lock\") or die; flock($f, 2) or die; truncate($f, 0); \
                select((select($f), $| = 1)[0]); print $f $$; \
                for (1..600) { last unless -e $ARGV[0]; select(undef, undef, undef, 0.05) }";
    r#"
unserve() {
  rm -f 'FAKE/serving'
  p=$(cat 'FAKE/serving-pid' 2>/dev/null) || return 0
  n=0; while kill -0 "$p" 2>/dev/null && [ $n -lt 250 ]; do sleep 0.02; n=$((n+1)); done
  rm -f 'FAKE/serving-pid'
}
serve() {
  unserve
  [ -e 'FAKE/no-serve' ] && return 0
  mkdir -p 'STATE'
  # Free, as taskman tells it (a shared lock taken at once). Perl, as macOS has no flock(1).
  perl -e 'open(my $f, "<", $ARGV[0]) or exit 0; exit(flock($f, 5) ? 0 : 1)' 'STATE/lock' \
    || return 0
  touch 'FAKE/serving'
  (cd 'STATE' && exec perl -e 'HOLD' 'FAKE/serving' --service-pane) </dev/null >/dev/null 2>&1 &
  echo $! > 'FAKE/serving-pid'
  n=0; until [ "$(cat 'STATE/lock' 2>/dev/null)" = $! ] || [ $n -ge 250 ]; do
    sleep 0.02; n=$((n+1))
  done
}
"#
    .replace("FAKE", &fake.display().to_string())
    .replace("STATE", &state.display().to_string())
    .replace("HOLD", hold)
}

/// Ends the stand-in for the service's taskman that `fake_service_taskman`'s `serve` started in
/// `fake`, if it runs, and waits for it to be gone.
pub fn unserve(fake: &Path) {
    let _ = std::fs::remove_file(fake.join("serving"));
    if let Ok(pid) = std::fs::read_to_string(fake.join("serving-pid"))
        && let Ok(pid) = pid.trim().parse::<i32>()
    {
        let until = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only checks that the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = std::fs::remove_file(fake.join("serving-pid"));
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
