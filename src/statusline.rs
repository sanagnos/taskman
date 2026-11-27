//! `taskman statusline`: the status line command Claude Code sessions start with, through
//! `--settings` (`hook::settings_json`). Claude Code passes a status line command the account's
//! usage limits and has no other documented way to read them, so this saves them
//! (`limits::save`) and then becomes the user's own status line command, which sees the same
//! input and prints what it always printed. With no status line of their own it prints nothing,
//! which takes no row.
//!
//! It never runs a command Claude Code wouldn't have run: see `own`, and "Usage limits" in
//! docs/design.md.

use crate::limits;
use crate::store::Cli;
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
/// ends there.
const NESTED: &str = "TASKMAN_STATUSLINE";

/// The key Claude Code reads a status line from, in every settings file.
const KEY: &str = "statusLine";

/// The fields Claude Code documents for it.
const FIELDS: [&str; 5] = ["type", "command", "padding", "refreshInterval", "hideVimModeIndicator"];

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

/// What a session in `folders` (its own, and its project's main checkout, whose
/// `settings.local.json` Claude Code reads from a worktree too) does about the user's status line,
/// their settings being in `home`.
///
/// Claude Code picks a status line from the project's two settings files, then the user's, and
/// skips a file whole when any key in it is wrong ("Files with errors are skipped entirely"), so
/// only it knows which file counts. taskman runs a command from the user's own file only, and
/// only when that is the one file that names a status line:
///
/// - A project file that so much as mentions one: `Leave`. Nothing in a repository is run by
///   taskman, and Claude Code shows the project's line by its own rules.
/// - The user's file names one, whole and of the documented shape: `Run`. Anything else there
///   that mentions one (a file that isn't JSON, a field of another type or name): `Leave`.
///
/// What's left: a user file with a status line of the right shape and a mistake in another key,
/// which Claude Code skips and taskman can't see. Its command is still the user's own.
pub fn own(folders: &[&Path], home: &Path) -> Own {
    for folder in folders {
        for file in ["settings.json", "settings.local.json"] {
            match mentions(&folder.join(".claude").join(file)) {
                Ok(None) => {}
                Ok(Some(_)) | Err(()) => return Own::Leave,
            }
        }
    }
    match mentions(&home.join("settings.json")) {
        Ok(None) => Own::Quiet,
        Ok(Some(text)) => command(&text).unwrap_or(Own::Leave),
        Err(()) => Own::Leave,
    }
}

/// The text of the settings file at `path` if it mentions a status line anywhere, as a key or not.
/// None for a file that doesn't, or isn't there; an error for one that can't be read.
fn mentions(path: &Path) -> Result<Option<Vec<u8>>, ()> {
    match std::fs::read(path) {
        Ok(text) if text.windows(KEY.len()).any(|w| w == KEY.as_bytes()) => Ok(Some(text)),
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

/// The user's status line from their settings file's `text`: None unless the file is a JSON
/// object whose status line is of the shape Claude Code documents, every field of its type.
fn command(text: &[u8]) -> Option<Own> {
    let settings: Value = serde_json::from_slice(text).ok()?;
    let line = match settings.as_object()?.get(KEY) {
        Some(line) => line.as_object()?,
        // Mentioned, but not as the key: a hook's command, say.
        None => return Some(Own::Quiet),
    };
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

/// What a session starting in `cwd`, of the project whose main checkout is `repo`, does about the
/// user's status line (`own`). Read once, at its start.
pub fn at_start(cwd: &Path, repo: &Path) -> Own {
    own(&[cwd, repo], &Cli::Claude.home())
}

/// The folders whose settings files a running session's status line checks: the folder Claude
/// Code says the session started in, and the ones taskman started it with.
fn folders(input: &[u8]) -> Vec<PathBuf> {
    let named = serde_json::from_slice::<Value>(input)
        .ok()
        .and_then(|v| v["workspace"]["project_dir"].as_str().map(PathBuf::from));
    let ours = ["TASKMAN_CWD", "TASKMAN_REPO"].map(|var| std::env::var_os(var).map(PathBuf::from));
    let mut all: Vec<PathBuf> =
        named.into_iter().chain(ours.into_iter().flatten()).filter(|p| p.is_absolute()).collect();
    all.sort();
    all.dedup();
    all
}

/// `taskman statusline`, run by Claude Code with the status line's input on stdin.
pub fn run() -> i32 {
    let mut input = Vec::new();
    if std::io::stdin().read_to_end(&mut input).is_err() {
        return 0;
    }
    // First, and whatever becomes of it: a run can be ended at any moment (Claude Code ends one
    // still going when the next is due), and the user's line must print whether this worked.
    if let Some(status) = std::env::var_os("TASKMAN_STATUS_FILE")
        && let Ok(text) = std::str::from_utf8(&input)
        && let Some(reading) = Cli::Claude.limits(text, crate::util::now())
    {
        let _ = limits::save(Path::new(&status), reading);
    }
    if std::env::var_os(NESTED).is_some() {
        return 0;
    }
    let folders = folders(&input);
    let folders: Vec<&Path> = folders.iter().map(PathBuf::as_path).collect();
    match own(&folders, &Cli::Claude.home()) {
        Own::Run(command) => hand_over(&command, &input),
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
fn hand_over(command: &str, input: &[u8]) -> i32 {
    let mut sh = Command::new("/bin/sh");
    sh.arg("-c").arg(command).env(NESTED, "1");
    match input_file(input) {
        Ok(file) => {
            sh.stdin(Stdio::from(file));
            // Returns only when the shell couldn't start: nothing to print then.
            let _ = sh.exec();
            0
        }
        Err(_) => piped(sh, input),
    }
}

/// `input` in a file with no name, open at its start: stdin for a process that this one becomes,
/// which a pipe can't be, as nothing would be left to fill it.
fn input_file(input: &[u8]) -> std::io::Result<File> {
    let path = std::env::temp_dir().join(format!("taskman-statusline-{}", std::process::id()));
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

    /// A project folder and a home for the user's settings, each as the test wrote them.
    struct Files {
        project: PathBuf,
        main: PathBuf,
        home: PathBuf,
    }

    impl Files {
        fn new(name: &str) -> Files {
            let dir = store::scratch::dir().join("statusline").join(name);
            let f =
                Files { project: dir.join("wt"), main: dir.join("acme"), home: dir.join("home") };
            for d in [&f.project, &f.main, &f.home] {
                std::fs::create_dir_all(d.join(".claude")).unwrap();
            }
            f
        }

        fn user(&self, text: &str) -> &Self {
            std::fs::write(self.home.join("settings.json"), text).unwrap();
            self
        }

        fn project(&self, folder: &Path, file: &str, text: &str) -> &Self {
            std::fs::write(folder.join(".claude").join(file), text).unwrap();
            self
        }

        fn own(&self) -> Own {
            own(&[&self.project, &self.main], &self.home)
        }
    }

    const THEIRS: &str =
        r#"{"statusLine":{"type":"command","command":"~/bin/line.sh","padding":2}}"#;

    #[test]
    fn runs_the_users_own_status_line_and_prints_nothing_without_one() {
        let f = Files::new("user");
        assert_eq!(f.own(), Own::Quiet, "no settings file");
        assert_eq!(f.user(r#"{"model":"opus"}"#).own(), Own::Quiet);
        assert_eq!(f.user(THEIRS).own(), Own::Run("~/bin/line.sh".into()));
        let every = r#"{"statusLine":{"type":"command","command":"date","refreshInterval":5,"hideVimModeIndicator":true}}"#;
        assert_eq!(f.user(every).own(), Own::Run("date".into()));
        // An empty command is none, as Claude Code takes it.
        let empty = r#"{"statusLine":{"type":"command","command":"  "}}"#;
        assert_eq!(f.user(empty).own(), Own::Quiet);
        // The word in a hook's command isn't a status line.
        let hook =
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo statusLine"}]}]}}"#;
        assert_eq!(f.user(hook).own(), Own::Quiet);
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
            // Not JSON as taskman reads it: a comment, a trailing comma, half a file.
            "{\n  // mine\n  \"statusLine\":{\"type\":\"command\",\"command\":\"date\"}}",
            r#"{"statusLine":{"type":"command","command":"date"},}"#,
            r#"{"statusLine":{"type":"command","command":"da"#,
            r#"[{"statusLine":{"type":"command","command":"date"}}]"#,
        ] {
            assert_eq!(f.user(odd).own(), Own::Leave, "{odd}");
        }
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
            ("settings.json", "// statusLine"),
            (
                "settings.json",
                r#"{"statusLine":{"type":"command","command":"date"},"permissions":5}"#,
            ),
        ] {
            for main in [false, true] {
                let f = Files::new(&format!("project-{main}"));
                f.user(THEIRS);
                let folder = if main { &f.main } else { &f.project };
                assert_eq!(f.project(folder, file, text).own(), Own::Leave, "{file}: {text}");
                std::fs::remove_file(folder.join(".claude").join(file)).unwrap();
                assert_eq!(f.own(), Own::Run("~/bin/line.sh".into()));
            }
        }
        // A project file with no word of one changes nothing.
        let f = Files::new("project-none");
        f.user(THEIRS).project(&f.project, "settings.json", r#"{"permissions":{"allow":[]}}"#);
        assert_eq!(f.own(), Own::Run("~/bin/line.sh".into()));
        // A settings file that can't be read is one taskman can't vouch for.
        let f = Files::new("unreadable");
        std::fs::create_dir_all(f.project.join(".claude/settings.json")).unwrap();
        assert_eq!(f.user(THEIRS).own(), Own::Leave);
        let f = Files::new("unreadable-home");
        std::fs::create_dir_all(f.home.join("settings.json")).unwrap();
        assert_eq!(f.own(), Own::Leave);
    }

    #[test]
    fn checks_the_folder_claude_code_names_and_the_ones_taskman_started_it_in() {
        let input =
            br#"{"workspace":{"project_dir":"/src/acme-wt","current_dir":"/src/acme-wt/src"}}"#;
        // The environment is the test process's own: only what the input names is certain here.
        assert!(folders(input).contains(&PathBuf::from("/src/acme-wt")));
        assert!(!folders(input).contains(&PathBuf::from("/src/acme-wt/src")));
        for none in [&b"{}"[..], b"", b"not json", br#"{"workspace":{"project_dir":"relative"}}"#] {
            assert!(!folders(none).iter().any(|p| p.is_relative()));
        }
    }

    #[test]
    fn the_input_file_reads_from_its_start_and_has_no_name() {
        let mut file = input_file(b"{\"a\":1}").unwrap();
        let mut back = String::new();
        file.read_to_string(&mut back).unwrap();
        assert_eq!(back, "{\"a\":1}");
        let name = format!("taskman-statusline-{}", std::process::id());
        assert!(!std::env::temp_dir().join(name).exists());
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
