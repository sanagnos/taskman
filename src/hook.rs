//! `taskman hook <state>`: run by the Claude Code and Codex hooks in sessions taskman launched.
//! Records the session's state and id to the ticket's status file, which the TUI polls, and each
//! finished turn, and each message it sends or gets, to its log (`events_log`).
//! It must never block or fail loudly, so every error is swallowed.

use crate::events_log;
use crate::git;
use crate::limits;
use crate::status_file::{self, HookState, Reason, Record};
use crate::statusline::{self, Line, Own};
use crate::store::Cli;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// taskman's own files, which a Claude session's file tools may not change: what taskman reads
/// back as its state, config and tokens. taskman's commands write them as a process of their
/// own, which no rule sees, so `taskman add` and the hooks still reach them.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Guarded {
    /// Folders nothing under may be edited: the state folder, and the config folder when it's
    /// taskman's own.
    pub folders: Vec<PathBuf>,
    /// Single files that may not be edited: config.json and what `taskman remote` keeps, when
    /// `TASKMAN_CONFIG` puts them in folders that may hold other things.
    pub files: Vec<PathBuf>,
    /// Folders nothing under may be read either: the token files and what `taskman remote` keeps
    /// (its login, the box's ssh key), which `folders` covers for edits.
    pub secret: Vec<PathBuf>,
    /// Single files that may not be read either, for the same reason as `files`, which covers
    /// them for edits; and what a save of one that was interrupted left beside it, for both
    /// (`token_file::is_temporary`).
    pub secret_files: Vec<PathBuf>,
}

impl Guarded {
    /// taskman's files as it finds them itself: the state folder, and the config folder or, with
    /// `TASKMAN_CONFIG`, the file, its tokens folder and `taskman remote`'s files.
    pub fn current() -> Self {
        Self::of(
            crate::store::own_config_dir(),
            crate::remote::kept(),
            crate::remote::folder_is_anothers,
        )
    }

    /// `current`, with the config folder when it's taskman's `own`, the remote client's folder and
    /// its files' names, and whether that folder is someone else's, asked only when the config
    /// folder isn't taskman's.
    fn of(
        own: Option<PathBuf>,
        (remote, names): (PathBuf, Vec<&str>),
        anothers: impl FnOnce() -> bool,
    ) -> Self {
        let mut g = Guarded::default();
        g.folders.extend(forms(&crate::store::state_dir()));
        match own {
            Some(dir) => {
                g.folders.extend(forms(&dir));
                g.secret.extend(forms(&remote));
            }
            None => {
                g.files.extend(forms(&crate::store::config_path()));
                g.folders.extend(forms(&crate::token_file::dir()));
                // By name: a folder called `remote` beside the user's file may be their own, and
                // then so may what's in it by such a name, so not there. Otherwise before the
                // first login too, as a session keeps the rules it started with. The folder's
                // forms, not each file's: a file's can't be told before login makes the folder.
                if !anothers() {
                    let folders = forms(&remote);
                    let files = names.iter().flat_map(|n| folders.iter().map(move |f| f.join(n)));
                    g.secret_files.extend(files);
                    g.files.extend(g.secret_files.clone());
                }
            }
        }
        g.secret.extend(forms(&crate::token_file::dir()));
        g
    }

    /// Claude's permission rules for these: `deny` rules, which no other settings or mode can
    /// allow (code.claude.com/docs/en/permissions). An `Edit` rule covers every tool that edits
    /// files, Write included, and redirects in a shell command Claude can read; a `Write` rule
    /// would match nothing. A path that isn't UTF-8, or holds a control character, gets no rule
    /// and is left out.
    pub fn deny_rules(&self) -> Vec<String> {
        let folders = self.folders.iter().filter_map(|p| pattern(p, true));
        let files = self.files.iter().filter_map(|p| pattern(p, false));
        let left = || self.secret_files.iter().filter_map(|p| interrupted(p));
        let edit = folders.chain(files).chain(left()).map(|r| format!("Edit({r})"));
        let secret = self.secret.iter().filter_map(|p| pattern(p, true));
        let secret = secret.chain(self.secret_files.iter().filter_map(|p| pattern(p, false)));
        let secret = secret.chain(left());
        let read = secret.map(|r| format!("Read({r})"));
        let mut seen = std::collections::HashSet::new();
        edit.chain(read).filter(|r| seen.insert(r.clone())).collect()
    }
}

/// As `pattern`, for what an interrupted save of `file` left beside it (`.NAME.PID-N.tmp`).
fn interrupted(file: &Path) -> Option<String> {
    let start = format!(".{}.", file.file_name()?.to_str()?);
    Some(format!("{}*tmp", pattern(&file.with_file_name(start), false)?))
}

/// `p` made absolute against the folder taskman was started in, as taskman opens it, then also as
/// the system resolves it when that differs: a deny rule matches either the path a tool is given or
/// the file it resolves to, so a path through a link (macOS's `/var`, a linked home) needs both
/// forms to cover a tool given the other. A file not made yet resolves through its folder.
pub(crate) fn forms(p: &Path) -> Vec<PathBuf> {
    let Ok(abs) = std::path::absolute(p) else { return vec![] };
    let real = std::fs::canonicalize(&abs).ok().or_else(|| {
        let real = std::fs::canonicalize(abs.parent()?).ok()?;
        Some(real.join(abs.file_name()?))
    });
    let mut out = vec![abs];
    out.extend(real.filter(|r| *r != out[0]));
    out
}

/// Absolute path `p` as a rule's content, for everything under it when it's a `folder`: `//` then
/// the path, since one leading `/` would mean the folder of the settings. Escaped twice, in this
/// order. First for gitignore, which rules' patterns follow: `\ * ? [ ]`, and a file's trailing
/// space, which gitignore would drop. Then for Claude, which undoes `\\`, `\(` and `\)` in a rule's
/// content before gitignore sees it, and whose own rule writer escapes those three the same way.
/// With only the first, a path holding `\` named another path, and its rule matched nothing
/// (checked with Claude Code 2.1.330). A path with a control character gets no rule, as one that
/// isn't UTF-8: gitignore reads a pattern per line, so a line break would leave a second pattern,
/// relative and matching at any depth.
pub(crate) fn pattern(p: &Path, folder: bool) -> Option<String> {
    let s = p.to_str().filter(|s| s.starts_with('/') && !s.chars().any(char::is_control))?;
    let mut glob = String::from("/");
    for c in s.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']') {
            glob.push('\\');
        }
        glob.push(c);
    }
    let glob = if folder {
        // `/` itself would leave `/**`, which is the settings' folder, not the root.
        let base = glob.trim_end_matches('/');
        (base.len() > 1).then(|| format!("{base}/**"))?
    } else {
        let trimmed = glob.trim_end_matches(' ');
        format!("{trimmed}{}", r"\ ".repeat(glob.len() - trimmed.len()))
    };
    let mut content = String::new();
    for c in glob.chars() {
        if matches!(c, '\\' | '(' | ')') {
            content.push('\\');
        }
        content.push(c);
    }
    Some(content)
}

/// What the TUI decides of a session when it starts it, for its hooks and the commands it runs.
/// Each hook's command carries it as arguments (`words`), which is what `taskman hook` goes by
/// (`Told`): where the session's record goes and where its git runs are fixed at its start, and
/// don't depend on the environment the CLI runs a hook with.
#[derive(Debug, Clone, Copy)]
pub struct Session<'a> {
    /// The ticket's key, or the agent's: with `repo`, which session a command run in it is in
    /// (`store::session_env`).
    pub ticket: &'a str,
    /// Its status file (`store::status_file`).
    pub status: &'a Path,
    /// The folder it's started in.
    pub cwd: &'a Path,
    /// Its project's folder.
    pub repo: &'a Path,
    /// Its name, as other sessions message it.
    pub name: &'a str,
    /// Which start of it this is (`app::launch_id`).
    pub launch: &'a str,
    pub cli: Cli,
    /// The CLI's version, when it's known: which hooks it can be given.
    pub version: Option<&'a str>,
}

impl Session<'_> {
    /// What follows `hook <state>` in each hook's command, as shell words. Empty when a path
    /// isn't UTF-8, which neither the settings' JSON nor taskman's own arguments can carry: that
    /// session's hooks go by its environment, as one an older taskman started.
    fn words(&self) -> String {
        let path = |p: &Path| p.to_str().map(quote);
        let (Some(status), Some(cwd), Some(repo)) =
            (path(self.status), path(self.cwd), path(self.repo))
        else {
            return String::new();
        };
        format!(
            " --status {status} --cwd {cwd} --repo {repo} --name {} --launch {} --cli {}",
            quote(self.name),
            quote(self.launch),
            quote(self.cli.label())
        )
    }

    /// The variables that name the session to the commands it runs (`taskman status`, `add`,
    /// `move`, `wake`, `events`), as the settings' `env`. Those can't be told on a command line,
    /// as the model types them. The session's process has the variables too (`App::launch`);
    /// the settings taskman passes say them again, so a command sees them however the CLI makes
    /// up its environment.
    fn env(&self) -> Value {
        let mut env = json!({ "TASKMAN_TICKET": self.ticket });
        if let Some(repo) = self.repo.to_str() {
            env["TASKMAN_REPO"] = json!(repo);
        }
        env
    }
}

/// The status line a Claude session starts with, `taskman statusline`, which saves the account's
/// usage limits and then runs the user's own (`line`). None where Claude Code is left to pick the
/// line itself (`Own::Leave`).
fn status_line(exe: &Path, line: &Line) -> Option<Value> {
    let mut setting = json!({ "type": "command", "command": line.command(exe)? });
    // With a line of the user's own, theirs runs each time taskman's does, so how often is
    // theirs to say. Claude Code merges the two objects key by key: their `refreshInterval` and
    // `padding` stand.
    if line.own == Own::Quiet {
        setting["refreshInterval"] = json!(statusline::EVERY_SECS);
    }
    Some(setting)
}

/// The `--settings` JSON that wires every relevant hook event to `taskman hook`, telling it of
/// `session`, lets `taskman status`, `taskman events`, `taskman add`, `taskman project add`,
/// `taskman move`, `taskman wake`, `taskman send`, `taskman read` and `taskman posts` run without a
/// prompt, keeps the session's file tools off `guarded`, and adds the status line that reads the account's usage
/// limits (`status_line`). The hooks its version may not know are added only when it does
/// (`add_newer_hooks`).
pub fn settings_json(exe: &Path, guarded: &Guarded, session: &Session, line: &Line) -> String {
    let told = session.words();
    let mut settings = json!({ "env": session.env(), "hooks": hooks(|state| {
        format!("{} hook {state}{told}", shell_quote(exe))
    }),
    // The briefs point sessions here. status only reads; events only reads a file the TUI writes,
    // and prints nothing but ticket keys, PR numbers and fixed words (`events::Event`); move moves
    // a Local files ticket between columns; add opens tickets, but an agent or a role, which
    // becomes a system prompt, waits for the user to approve it in taskman (`App::take_inbox`), as
    // text a session read may be what asked for it; project add waits for them too, whatever it
    // asks for (`add::Request::asks_for_project`); wake starts a sleeping ticket session again, as
    // selecting it does; send leaves another session a message, which that one is told is an agent's
    // and approves nothing, and read shows the session those sent to it; posts reads and writes the
    // project's message board, where a session's decision waits for the user too and it deletes
    // only its own posts (`posts::Board`). The rest keep to the
    // session's own project (`cli::confine`), since the rules can't tell arguments apart, and so
    // does the session once a project was added. `taskman close` is left out on purpose: it stops
    // sessions and removes worktrees, so the session's own permission settings decide. So is
    // `taskman title`: what it writes shows on the user's card, so where Claude asks, the prompt
    // shows them the text first, and they can allow it for good.
    "permissions": {
        "allow": [
            "Bash(taskman status:*)",
            "Bash(taskman events:*)",
            "Bash(taskman add:*)",
            "Bash(taskman project add:*)",
            "Bash(taskman move:*)",
            "Bash(taskman wake:*)",
            "Bash(taskman send:*)",
            "Bash(taskman read:*)",
            "Bash(taskman posts:*)"
        ],
        "deny": guarded.deny_rules(),
    }});
    add_newer_hooks(&mut settings["hooks"], exe, session);
    if let Some(line) = status_line(exe, line) {
        settings["statusLine"] = line;
    }
    settings.to_string()
}

/// Adds the hooks that came later to Claude Code, by the session's version. One that isn't known
/// gets none: a version from before a hook warns of it in a dialog, or drops all of taskman's.
///
/// FileChanged, for the session's wake file, is how it's told of a message (`ring`). Its `matcher`
/// has Claude Code watch the file, and so does the `watchPaths` the hook prints at SessionStart and
/// CwdChanged (`WATCH`), the documented way: another hook's `watchPaths` replaces taskman's, and
/// the matcher holds. Interrupt says that the user stopped a turn.
fn add_newer_hooks(hooks: &mut Value, exe: &Path, session: &Session) {
    let told = session.words();
    let command = |word: &str| format!("{} hook {word}{told}", shell_quote(exe));
    let can_be_told = session.cli.cant_be_told(session.version, session.status).is_none();
    if let Some(matcher) = crate::ring::matcher(session.status).filter(|_| can_be_told) {
        let hook = |command: String| json!({ "type": "command", "command": command, "timeout": CLAUDE_HOOK_TIMEOUT });
        let mut wake = hook(command("wake"));
        wake["asyncRewake"] = json!(true);
        hooks["FileChanged"] = json!([{ "matcher": matcher, "hooks": [wake] }]);
        hooks["CwdChanged"] = json!([{ "hooks": [hook(command("watch") + " " + WATCH)] }]);
        hooks["SessionStart"][0]["hooks"][0]["command"] = json!(command("idle") + " " + WATCH);
    }
    if Cli::hooks_interrupts(session.version) {
        hooks["Interrupt"] = json!([{ "hooks": [{
            "type": "command",
            "command": command("done"),
            "timeout": CLAUDE_HOOK_TIMEOUT
        }]}]);
    }
}

/// Has a hook tell Claude Code to watch the session's wake file (`add_newer_hooks`).
const WATCH: &str = "--watch";

/// Each hook event taskman hears of, with the state its hook writes, running `command(state)`.
fn hooks(command: impl Fn(&str) -> String) -> Value {
    let cmd = |state: &str| {
        json!([{ "matcher": "*", "hooks": [{
            "type": "command",
            "command": command(state),
            "timeout": CLAUDE_HOOK_TIMEOUT
        }]}])
    };
    json!({
        "SessionStart": cmd("idle"),
        "UserPromptSubmit": cmd("working"),
        "PreToolUse": cmd("working"),
        "PostToolUse": cmd("working"),
        "Notification": cmd("needs"),
        "PermissionRequest": cmd("needs"),
        "Stop": cmd("done"),
        "SessionEnd": cmd("ended"),
    })
}

/// A sandboxed session's `--settings` JSON (`sandbox::launch::apply` adds what holds it in): its
/// hooks run `taskman sandbox-hook` in its jail, told its outbox `outbox` (the one folder of
/// taskman's they can write) and the rest on their command line, and no taskman command is
/// allowed, as none is available to it. Each hook's command ends `|| exit 1`, so a hook that
/// fails, as with a taskman too old to know `sandbox-hook`, which exits 2, fails as a plain
/// error: Claude Code reads exit 2 as blocking the tool call, the prompt or the stop. The status
/// line notes the account's limits and the session's cost in the outbox, and runs no command of
/// the user's. Err, saying why, when a path can't be written into a command line whole
/// (`Session::words`) or into the sandbox's settings (`sandbox::launch::apply`): the session
/// doesn't start with less.
#[cfg(target_os = "linux")]
pub fn sandboxed_settings_json(
    exe: &Path,
    outbox: &Path,
    session: &Session,
    policy: &crate::sandbox::Policy,
) -> Result<String, String> {
    let odd = |p: &Path| {
        format!(
            "{} isn't text, which its hooks' command line can't hold: rename or move it",
            crate::untrusted::path(p)
        )
    };
    let told = session.words();
    if told.is_empty() {
        return Err("a folder its hooks are told of isn't text, which their command line can't \
                    hold: rename or move it"
            .into());
    }
    let outbox_word = quote(outbox.to_str().ok_or_else(|| odd(outbox))?);
    let program = quote(exe.to_str().ok_or_else(|| odd(exe))?);
    let line = Line::sandboxed(outbox, session.launch).command(exe).ok_or_else(|| odd(exe))?;
    let hooks =
        hooks(|word| format!("{program} sandbox-hook {outbox_word} {word}{told} || exit 1"));
    let every = statusline::EVERY_SECS;
    let mut settings = json!({
        "hooks": hooks,
        "statusLine": { "type": "command", "command": line, "refreshInterval": every },
    });
    crate::sandbox::launch::apply(&mut settings, policy)?;
    Ok(settings.to_string())
}

/// `p` as one shell word: hooks run their command through a shell, and a path can hold a quote.
pub(crate) fn shell_quote(p: &Path) -> String {
    quote(&p.display().to_string())
}

/// `s` as one shell word.
pub(crate) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Codex hook events and the state each reports. Codex has no Notification event: approvals
/// come as PermissionRequest, and interrupts have their own event. Nothing fires when the user
/// approves (see "Inferred states" in docs/design.md).
const CODEX_HOOKS: [(&str, &str, &str); 8] = [
    ("SessionStart", "session_start", "idle"),
    ("UserPromptSubmit", "user_prompt_submit", "working"),
    ("PreToolUse", "pre_tool_use", "working"),
    ("PostToolUse", "post_tool_use", "working"),
    ("PermissionRequest", "permission_request", "needs"),
    ("Stop", "stop", "done"),
    ("Interrupt", "interrupt", "done"),
    ("SessionEnd", "session_end", "ended"),
];

/// Codex clamps Interrupt and SessionEnd hooks to 3 s (with a warning above that), so all use 3.
const CODEX_HOOK_TIMEOUT: u64 = 3;

/// What Claude Code gives each hook taskman adds, in seconds: the longest a CLI gives one.
const CLAUDE_HOOK_TIMEOUT: u64 = 5;

/// `-c` overrides that add the status hooks to a Codex session, and mark them trusted.
///
/// Codex skips hooks it hasn't trusted. Trust is a `hooks.state` entry holding the hook's
/// hash, and Codex reads those from `-c` too, so taskman trusts its own hooks for the session
/// without editing `~/.codex/config.toml` or bypassing trust for the user's other hooks. The key
/// and hash follow Codex's `hook_key` and `hook_hash` (codex-rs/hooks); if Codex changes them,
/// the hooks stop running and the sidebar no longer follows the session. Each command tells the
/// hook of `session`, as a Claude session's does (`Session::words`), and its hash is of the
/// command as it then is.
pub fn codex_config(exe: &Path, session: &Session) -> Vec<String> {
    let mut out = Vec::new();
    let mut state = serde_json::Map::new();
    let told = session.words();
    for (event, label, st) in CODEX_HOOKS {
        let command = format!("{} hook {st}{told}", shell_quote(exe));
        out.push(format!(
            "hooks.{event}=[{{hooks=[{{type=\"command\",command={},timeout={CODEX_HOOK_TIMEOUT}}}]}}]",
            json!(command)
        ));
        state.insert(
            format!("/<session-flags>/config.toml:{label}:0:0"),
            json!(codex_hook_hash(label, &command)),
        );
    }
    let entries: Vec<String> =
        state.iter().map(|(k, h)| format!("{}={{trusted_hash={h}}}", json!(k))).collect();
    out.push(format!("hooks.state={{{}}}", entries.join(",")));
    out
}

/// Codex's trust hash for a single command hook: sha256 of its normalized form as compact JSON
/// with sorted keys (serde_json's map is ordered).
fn codex_hook_hash(event_label: &str, command: &str) -> String {
    use sha2::{Digest, Sha256};
    let identity = json!({
        "event_name": event_label,
        "hooks": [{ "type": "command", "command": command, "timeout": CODEX_HOOK_TIMEOUT, "async": false }],
    });
    let hash = Sha256::digest(identity.to_string().as_bytes());
    format!("sha256:{}", hash.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

/// What a hook goes by besides its input: where its session's record goes, and what the TUI
/// decided of the session when it started it.
#[derive(Debug, Default, PartialEq)]
struct Told {
    /// The session's status file.
    status: PathBuf,
    /// The folder taskman started it in (`session_dir`).
    cwd: Option<PathBuf>,
    /// Its project's folder, whose git folders its git calls are given (`git::command_in`).
    repo: Option<PathBuf>,
    /// Its name, for the record.
    name: Option<String>,
    /// Which start of the session the hook belongs to, so the TUI can tell a record of an
    /// earlier one, written late (see `app::TicketView::takes`).
    launch: Option<String>,
    /// Its CLI's label (`logs_messages`).
    cli: Option<String>,
}

impl Told {
    /// From the hook's own command line (`parse`), which the TUI wrote when it started the
    /// session (`Session::words`): then nothing is taken from the environment, looked up with
    /// `env`. A command line that names no status file is one an older taskman wrote, whose
    /// sessions an update leaves running under the new binary: those say all of it in their
    /// environment, as they always did. None when neither does, outside a session of taskman's.
    fn read(args: &[String], env: impl Fn(&'static str) -> Option<OsString>) -> Option<Told> {
        if let Some(told) = Told::parse(args) {
            return Some(told);
        }
        let text = |name| env(name).and_then(|v| v.into_string().ok());
        let path = |name| env(name).map(PathBuf::from);
        Some(Told {
            status: path("TASKMAN_STATUS_FILE")?,
            cwd: path("TASKMAN_CWD"),
            repo: path("TASKMAN_REPO"),
            name: text("TASKMAN_SESSION_NAME"),
            launch: text("TASKMAN_LAUNCH"),
            cli: text("TASKMAN_CLI"),
        })
    }

    /// What `args`, the command line after `hook <state>`, says: `--status FILE`, `--cwd FOLDER`,
    /// `--repo FOLDER`, `--name NAME`, `--launch ID` and `--cli LABEL`, in any order. None when
    /// it names no status file. A folder or file that isn't an absolute path is left out, and
    /// anything else is skipped, so a later taskman can say more to this one.
    fn parse(args: &[String]) -> Option<Told> {
        let path = |arg: Option<&String>| arg.map(PathBuf::from).filter(|p| p.is_absolute());
        let mut told = Told::default();
        let mut status = None;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--status" => status = path(args.next()),
                "--cwd" => told.cwd = path(args.next()),
                "--repo" => told.repo = path(args.next()),
                "--name" => told.name = args.next().cloned(),
                "--launch" => told.launch = args.next().cloned(),
                "--cli" => told.cli = args.next().cloned(),
                _ => {}
            }
        }
        Some(Told { status: status?, ..told })
    }
}

/// `taskman hook wake <args>`, which Claude Code runs as the session's wake file changes: prints
/// the line that tells the session of its message, as an error, and exits 2, which is what has
/// Claude Code bring it to the session (`asyncRewake`). Nothing new to tell exits 0.
pub fn wake(args: &[String]) -> i32 {
    let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
    let told = Told::read(args, std::env::var_os);
    let Some(id) = told.and_then(|t| crate::ring::answer(&t.status)) else { return 0 };
    eprintln!("{}", crate::message::wake_up(Cli::Claude, id));
    2
}

/// What a hook prints for Claude Code to watch the wake file of the session at `status`: for the
/// two events that can say so.
fn watch(event: &str, status: &Path) -> Option<Value> {
    matches!(event, "SessionStart" | "CwdChanged").then(|| {
        json!({ "hookSpecificOutput": {
            "hookEventName": event,
            "watchPaths": [crate::ring::file(status)],
        }})
    })
}

/// `taskman hook <state> <args>`, with the CLI's hook input on stdin; for a sandboxed session's
/// (`taskman sandbox-hook`), run in its jail, `sandboxed` is its outbox (`outbox`), the one folder
/// of taskman's it can write: it keeps its own record there (`OUTBOX_RECORD`) and leaves the TUI
/// only words and numbers (`outbox::publish`). It runs no git and touches nothing else.
pub fn run(state_arg: &str, args: &[String], sandboxed: Option<&Path>) {
    let begun = begun();
    // A sandboxed session's goes by its command line alone: the environment and the input are the
    // CLI's, which the session's own settings can change.
    let told = match sandboxed {
        Some(outbox) => {
            let mut args = args.to_vec();
            args.extend(["--status".into(), outbox.join(OUTBOX_RECORD).display().to_string()]);
            Told::parse(&args)
        }
        None => Told::read(args, std::env::var_os),
    };
    let Some(told) = told else { return };
    let mut input = String::new();
    let _ = std::io::stdin().take(1 << 20).read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or(Value::Null);

    let path = told.status.as_path();
    if args.iter().any(|a| a == WATCH)
        && let Some(said) = watch(v["hook_event_name"].as_str().unwrap_or(""), path)
    {
        crate::cli::out!("{said}");
    }
    // CwdChanged's, which says nothing of the session's state.
    if state_arg == "watch" {
        return;
    }
    if v["hook_event_name"] == "PostToolUse" && sandboxed.is_none() {
        // Tell the TUI to refresh a panel right away when Claude may have changed what it shows.
        let tool = v["tool_name"].as_str().unwrap_or("");
        let command = v["tool_input"]["command"].as_str().unwrap_or("");
        if touches_jira(tool, command) {
            touch(&path.with_extension("jira"));
        }
        if touches_github(tool, command) {
            touch(&path.with_extension("gh"));
        }
    }
    // Which CLI the hook runs for, from what it was told; a session a much older taskman started
    // doesn't say.
    let cli = told.cli.as_deref().map(Cli::from_label);
    let (name, launch) = (told.name.as_deref(), told.launch.as_deref());
    if record_event(path, state_arg, &v, cli, name, launch, sandboxed).is_none() {
        save_limits(path, cli, &v);
        return;
    }
    if sandboxed.is_some() {
        return;
    }
    // Before the turn's log, whose git calls can use up what time the CLI gives a hook.
    save_limits(path, cli, &v);
    // After the status record, so the git calls a turn's end makes never hold up "done": nothing
    // reads the log for it, and a CLI ends a hook that takes too long (Codex after 3 s).
    if logs_messages(told.cli.as_deref()) {
        log_message(path, &v);
    }
    let dir = session_dir(told.cwd.clone(), &v);
    let stop_by = begun + stop_deadline(told.cli.as_deref());
    log_turn(path, &v, told.repo.as_deref(), dir.as_deref(), stop_by);
}

/// Writes the record of event `v` over the one at `path`, and what a sandboxed session's says in
/// its `outbox`. None when the event leaves the record as it is.
pub(crate) fn record_event(
    path: &Path,
    state_arg: &str,
    v: &Value,
    cli: Option<Cli>,
    name: Option<&str>,
    launch: Option<&str>,
    outbox: Option<&Path>,
) -> Option<Record> {
    in_turn(path, crate::events_log::TURN_TRIES, |prev| {
        let next = next_record(state_arg, v, prev, cli, name, launch)?;
        let stopped = v["hook_event_name"] == "Stop";
        // A prompt left open as it stood isn't written again, so the TUI, which may have seen a
        // key answer it, reads nothing new; but for a turn's end, which it hears of each time.
        if stopped || next != *prev || !still_asked(v, prev, cli, launch) {
            let _ = status_file::write(path, &next);
        }
        if let Some(outbox) = outbox {
            let _ = crate::outbox::publish(outbox, &next, stopped);
        }
        Some(next)
    })
}

/// Gives `f` the record at `path`, to write the next one over it. Hooks can run at once, as a
/// subagent's permission prompt and the end of the turn that started it do, so each waits for the
/// one before (`events_log::turn_to_write`), or the one that read first and wrote last would undo
/// the other. After `tries` it goes on all the same: a hook never hangs on this.
fn in_turn<T>(path: &Path, tries: u32, f: impl FnOnce(&Record) -> T) -> T {
    let _turn = path.parent().map(|dir| crate::events_log::turn_to_write(dir, tries));
    f(&status_file::read(path).unwrap_or_default())
}

/// The record a hook writes over `prev` for its event `v`; None leaves that as it is.
pub(crate) fn next_record(
    state_arg: &str,
    v: &Value,
    prev: &Record,
    cli: Option<Cli>,
    name: Option<&str>,
    launch: Option<&str>,
) -> Option<Record> {
    if still_asked(v, prev, cli, launch) {
        // With the time it had, which tells it from a prompt since (`Status::answered`).
        return Some(Record {
            background: background(cli, v, launch, prev),
            beside: match v["hook_event_name"].as_str() {
                Some("Stop") => Some(HookState::Done),
                Some("UserPromptSubmit") => Some(HookState::Working),
                _ => prev.beside,
            },
            ..prev.clone()
        });
    }
    let entry = entry_for(HookState::from_word(state_arg), v, prev)?;
    let sid = v["session_id"].as_str();
    let mut out = status_record(entry.state, sid, name, &entry.message, crate::util::now());
    out.reason = entry.reason;
    out.tool = entry.tool;
    out.input = entry.input;
    out.agent = entry.agent;
    out.launch = launch.filter(|l| !l.is_empty()).map(str::to_string);
    out.background = background(cli, v, out.launch.as_deref(), prev);
    if let Some(cli) = cli.filter(|c| c.told_by_hook()) {
        (out.prompted, out.stopped) = stop(cli, v, prev, out.launch.as_deref());
    }
    Some(out)
}

/// Whether the permission prompt `prev` records is still open after event `v`, which came from
/// something else the session does meanwhile: another subagent's tool call, one the asker ran
/// beside it, a background task's end, or the end of a turn that leaves the subagent that asks
/// running. Claude's reminder of a prompt comes once, so nothing would bring it back.
///
/// What the asker does next ends it: the tool it asked for ran, or it was declined and went on.
fn still_asked(v: &Value, prev: &Record, cli: Option<Cli>, launch: Option<&str>) -> bool {
    let Some(cli) = cli.filter(|c| c.tells_prompts_apart()) else { return false };
    if prev.state != HookState::Needs || !prev.permission() || prev.launch.as_deref() != launch {
        return false;
    }
    // Declined, it can end without another call.
    if prev.agent.as_deref().is_some_and(|id| cli.subagent_over(v, id)) {
        return false;
    }
    // A record from a prompt's reminder alone (another hook wrote over the prompt's own) names no
    // tool or asker: a subagent's calls leave it open, the session's own don't.
    let others = v["agent_id"].as_str() != prev.agent.as_deref();
    match v["hook_event_name"].as_str() {
        // Compacting starts the session again and answers nothing.
        Some("SessionStart") => v["source"] == "compact",
        Some("PreToolUse") => others,
        Some("PostToolUse") if prev.tool.is_none() => others,
        Some("PostToolUse") => {
            others
                || v["tool_name"].as_str() != prev.tool.as_deref()
                || input_text(&v["tool_input"]) != prev.input
        }
        Some("UserPromptSubmit") => {
            prev.agent.is_some() && !cli.typed_by_user(v["prompt"].as_str().unwrap_or(""))
        }
        Some("Stop") => prev.agent.as_deref().is_some_and(|id| cli.still_runs(v, id)),
        _ => false,
    }
}

/// The user's last prompt and whether they stopped a turn since (`Record::prompted`,
/// `Record::stopped`), after event `v`. Every other event keeps both: a turn another session's
/// message starts is none of the user's, nor are the tools it runs or its end.
fn stop(cli: Cli, v: &Value, prev: &Record, launch: Option<&str>) -> (Option<i64>, bool) {
    // Another start's says nothing of this one: the TUI keeps what it knows of that.
    let kept = match prev.launch.as_deref() == launch {
        true => (prev.prompted, prev.stopped),
        false => (None, false),
    };
    match v["hook_event_name"].as_str() {
        Some("Interrupt") => (kept.0, true),
        Some("UserPromptSubmit") if cli.typed_by_user(v["prompt"].as_str().unwrap_or("")) => {
            let ms = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_millis());
            // Never the last one's, as when two come at once or the clock was set back.
            let ms = i64::try_from(ms).unwrap_or(0);
            (Some(if kept.0 == Some(ms) { ms + 1 } else { ms }), false)
        }
        _ => kept,
    }
}

/// When this hook started, by its process's record (`process::own_age`), so that what loading it
/// took on a busy machine comes off its git calls' time ([`stop_deadline`]) rather than taking it
/// past the CLI's limit; now when that can't be read. A start further back than the longest a CLI
/// gives a hook isn't believed, as the CLI would have ended the hook by then: macOS records it on
/// the wall clock, which may have been stepped since.
fn begun() -> Instant {
    let now = Instant::now();
    crate::process::own_age()
        .filter(|age| *age <= Duration::from_secs(CLAUDE_HOOK_TIMEOUT))
        .and_then(|age| now.checked_sub(age))
        .unwrap_or(now)
}

/// The record a sandboxed session's hook keeps for itself in its outbox, as a status file: what
/// the next hook reads to tell its state (`entry_for`). The TUI never reads it.
pub const OUTBOX_RECORD: &str = "hook.json";

/// How many tasks the CLI still runs in the background, for a hook's record
/// (`Record::background`). Only a turn's end says: what its Stop hook's input lists
/// (`Cli::background_tasks`), none written for none. Every other hook's record keeps what the
/// last turn's end said (`prev`), whatever state it writes: a background subagent's own tool
/// calls run the session's hooks after that end, and the reminder that the session waits for
/// input can follow them, so a record that dropped the count would show a session whose
/// subagent still works as idle with nothing running. Not what another start of the CLI left
/// (`launch`): its tasks went with it.
fn background(cli: Option<Cli>, v: &Value, launch: Option<&str>, prev: &Record) -> Option<u32> {
    match v["hook_event_name"].as_str() {
        Some("Stop") => cli.and_then(|c| c.background_tasks(v)).filter(|tasks| *tasks > 0),
        _ if prev.launch.as_deref() == launch => prev.background,
        _ => None,
    }
}

/// Saves the account's usage limits for a CLI that writes them into the file its hooks name
/// (`Cli::limits_folder`: Codex's rollout files), beside the status file at `status`, as
/// `limits::last_in` reads them; a file that holds none leaves the last reading as it was.
///
/// Only at a hook that can follow a model response, which is what writes a new line: a tool's
/// end and the turn's; and at a session's start, which Codex was seen to run only as its first
/// turn begins (the TUI reads a resumed session's file before that, `App::read_limits`). That's
/// expected to show a conversation switched inside the CLI (`/resume`) a turn sooner; not seen.
fn save_limits(status: &Path, cli: Option<Cli>, v: &Value) {
    if !matches!(v["hook_event_name"].as_str(), Some("PostToolUse" | "Stop" | "SessionStart")) {
        return;
    }
    let Some((cli, folder)) = cli.and_then(|c| Some((c, c.limits_folder()?))) else { return };
    let Some(transcript) = v["transcript_path"].as_str().map(Path::new) else { return };
    if let Some(reading) = limits::last_in(cli, &folder, transcript) {
        let _ = limits::save(status, reading);
    }
}

/// Whether the session's CLI, by its label (a session a much older taskman started has none),
/// has messages to log. So a Codex prompt that merely starts as one stays out of the log.
fn logs_messages(cli: Option<&str>) -> bool {
    cli.is_none_or(|c| Cli::from_label(c).messages_agents())
}

/// The session's own folder: the one taskman started it in (`started`), not where its shell has
/// `cd`'d to, so a look into another worktree doesn't credit that branch's commits to it. A
/// session a much older taskman started has only the hook's `cwd`.
fn session_dir(started: Option<PathBuf>, v: &Value) -> Option<PathBuf> {
    started
        .filter(|d| !d.as_os_str().is_empty())
        .or_else(|| v["cwd"].as_str().map(PathBuf::from))
        .or_else(|| std::env::current_dir().ok())
}

/// How long a hook gives one git call to answer before asking it to end, and all a prompt's start
/// waits for its one call, stopping it included: so that call is asked to end at 550 ms
/// ([`git_limit`]), which is plenty for `rev-parse HEAD`.
const RELEASE_GIT_WAIT: Duration = Duration::from_millis(800);

/// How long after the hook's start ([`begun`]) a turn's end has all its git calls over, stopping
/// those that hang included, for a session of the CLI labelled `cli` (`Cli::stop_git_deadline`):
/// a hook its CLI ends hasn't written the turn's line, which matters more than what git says. From
/// the start, so a hook that a busy machine was slow to start has less time for git rather than
/// going past the limit. A session a much older taskman started doesn't say which CLI it runs, nor
/// one whose label this taskman doesn't know (which `Cli::from_label` would take for Claude's),
/// and either gets the shortest.
fn release_stop_deadline(cli: Option<&str>) -> Duration {
    match cli.and_then(Cli::named) {
        Some(cli) => cli.stop_git_deadline(),
        None => Cli::ALL.into_iter().map(Cli::stop_git_deadline).min().unwrap_or_default(),
    }
}

// The unit tests run real git on machines that may be busy, and a hook's limit isn't what they're
// about, so they get longer limits; a unit test checks the release values against the CLIs'.

/// [`RELEASE_GIT_WAIT`], but for the unit tests.
const GIT_WAIT: Duration = if cfg!(test) { Duration::from_secs(60) } else { RELEASE_GIT_WAIT };

/// [`release_stop_deadline`], but for the unit tests.
fn stop_deadline(cli: Option<&str>) -> Duration {
    if cfg!(test) { Duration::from_secs(300) } else { release_stop_deadline(cli) }
}

/// The least time a git call is started with: less starts git only to stop it.
const GIT_FLOOR: Duration = Duration::from_millis(50);

/// How a git call came out.
#[derive(Debug, PartialEq)]
enum Git {
    /// What it printed.
    Out(String),
    /// It ran and said no.
    Failed,
    /// It took too long or couldn't run, which says nothing about what was asked.
    NoAnswer,
}

/// The limit to give a git call that has `left` to be over in, at most `wait`: a git that doesn't
/// end when asked at its limit takes `proc::STOP_GRACE` more before it's killed, which comes off
/// what's left, so the call is over in time either way. Off what's left, not off `wait`: a slow
/// git still answering at a turn's end gets its whole `wait` while there's time for the grace
/// after it. Zero when that leaves too little to run it in ([`GIT_FLOOR`]).
fn git_limit(left: Duration, wait: Duration) -> Duration {
    let limit = left.saturating_sub(crate::proc::STOP_GRACE).min(wait);
    if limit < GIT_FLOOR { Duration::ZERO } else { limit }
}

/// Runs `git args` in `dir`, a checkout of the project at `repo`, over by the time `until` at the
/// latest, the stopping of a git that hangs included, and asked to end after `GIT_WAIT` at most
/// ([`git_limit`]). Given the project's git folders (`git::command_in`): `dir` may be a worktree,
/// whose own `.git` file git would otherwise go by. With no `repo`, as in a session a much older
/// taskman started, `dir` is taken for a project's own folder.
fn git_call(repo: Option<&Path>, dir: &Path, args: &[&str], until: Instant) -> Git {
    let limit = git_limit(until.saturating_duration_since(Instant::now()), GIT_WAIT);
    if limit.is_zero() {
        return Git::NoAnswer;
    }
    match git::run_in(repo.unwrap_or(dir), dir, args, limit) {
        Ok(out) if out.status.success() => {
            Git::Out(String::from_utf8_lossy(&out.stdout).into_owned())
        }
        Ok(_) => Git::Failed,
        Err(_) => Git::NoAnswer,
    }
}

/// What `git args` printed in `dir`; None when it failed or gave no answer.
fn git_out(repo: Option<&Path>, dir: &Path, args: &[&str], until: Instant) -> Option<String> {
    match git_call(repo, dir, args, until) {
        Git::Out(out) => Some(out),
        Git::Failed | Git::NoAnswer => None,
    }
}

/// Adds to the session's log a line for a message another session sent it, which comes as a prompt,
/// or one it sent, which is a tool call. From the hooks' own input only.
fn log_message(status: &Path, v: &Value) {
    let log = events_log::log_path(status);
    let now = crate::util::now();
    match v["hook_event_name"].as_str().unwrap_or("") {
        "UserPromptSubmit" => {
            // Before `log_turn` notes this prompt: was a turn under way when it came?
            let noted = events_log::read_pending(&events_log::pending_path(status));
            let during = noted.head.is_some() && !noted.after_stop;
            let prompt = v["prompt"].as_str().unwrap_or("");
            if let Some(m) = events_log::received(prompt, during, now) {
                let _ = events_log::append_message(&log, &m);
            }
        }
        "PostToolUse" => {
            let tool = v["tool_name"].as_str().unwrap_or("");
            if let Some(s) = events_log::sent(tool, &v["tool_input"], &v["tool_response"]) {
                let m = events_log::Message {
                    peer: events_log::peer_at(&log, &s.to),
                    text: s.text,
                    ts: now,
                    ..events_log::Message::default()
                };
                let _ = events_log::append_message(&log, &m);
            }
        }
        _ => {}
    }
}

/// Adds to the session's log (`events_log`) for a hook event in the session working in `dir`, a
/// checkout of the project at `repo`: a prompt notes the commit the turn starts on, an edit the
/// files, and the turn's end, its git calls over by `stop_by` ([`stop_deadline`]), writes its line
/// from those and the CLI's last message. From the hooks' own input only, never the CLI's
/// transcript, whose format is its own.
fn log_turn(status: &Path, v: &Value, repo: Option<&Path>, dir: Option<&Path>, stop_by: Instant) {
    let pending = events_log::pending_path(status);
    let log = events_log::log_path(status);
    let now = crate::util::now();
    match v["hook_event_name"].as_str().unwrap_or("") {
        "UserPromptSubmit" => {
            if let Some(h) = dir.and_then(|d| head(repo, d)) {
                let _ = events_log::note_start(&pending, &h, now);
            }
        }
        "PostToolUse" => {
            let tool = v["tool_name"].as_str().unwrap_or("");
            let edited = events_log::edited(tool, &v["tool_input"], dir.unwrap_or(Path::new("")));
            let _ = events_log::note_files(&pending, &edited);
        }
        "Stop" => {
            let noted = events_log::read_pending(&pending);
            let until = stop_by;
            // First, as it's two quick calls where a big repository's log can take all the time.
            let on_origin = match (noted.since, dir) {
                (Some(since), Some(dir)) => reached_origin_since(repo, dir, since, until),
                _ => false,
            };
            let mut files = noted.files;
            let mut commits = Vec::new();
            if let (Some(from), Some(dir)) = (noted.head, dir)
                && let Some(made) = made_since(repo, dir, &from, until)
            {
                // What the commits changed, so files a shell command or formatter wrote count
                // too once they're committed.
                for f in made.files {
                    if !files.contains(&f) {
                        files.push(f);
                    }
                }
                commits = made.commits;
            }
            // Claude's and Codex's Stop both carry it (Claude Code 2.1.309, Codex 0.163).
            let message = v["last_assistant_message"].as_str().unwrap_or("");
            let mut turn = events_log::Turn::new(message, files, commits, now);
            turn.session_id = v["session_id"].as_str().map(str::to_string);
            turn.on_origin = on_origin;
            if events_log::append(&log, &turn).is_ok() {
                // A Stop hook of the user's own can keep Claude going with no new prompt
                // (`stop_hook_active`): the commit it ends on starts what follows, until a prompt
                // starts a turn of its own.
                let _ = std::fs::remove_file(&pending);
                if let Some(h) = dir.and_then(|d| head_by(repo, d, until)) {
                    let _ = events_log::note_stop(&pending, &h, now);
                }
            }
        }
        _ => {}
    }
}

/// The commit checked out in `dir`; None outside a repository or before its first commit.
fn head(repo: Option<&Path>, dir: &Path) -> Option<String> {
    head_by(repo, dir, Instant::now() + GIT_WAIT)
}

/// `head`, by the time `until`.
fn head_by(repo: Option<&Path>, dir: &Path, until: Instant) -> Option<String> {
    let head = ["rev-parse", "--verify", "-q", "HEAD"];
    let id = git_out(repo, dir, &head, until)?.trim().to_string();
    (!id.is_empty()).then_some(id)
}

/// Whether the branch checked out in `dir` reached origin after `since`, in seconds since the
/// epoch, from what git recorded: a push updates `refs/remotes/origin/<branch>` and its reflog says
/// `update by push`, which a dry run, a refused push or a fetch doesn't. So no command is parsed,
/// which would take `echo "git push"` for one and miss a push from a script, and Claude and Codex
/// are alike.
///
/// It says the branch got there, not who pushed it: worktrees share that reflog, so a push from the
/// main checkout or another session counts, and so does one after an interrupted turn, which leaves
/// `since` at its start. It can also miss one, as the branch must still be this ref when the turn
/// ends. A second is the reflog's finest, so one in the very second `since` counts for neither side
/// of it, rather than for both turns.
fn reached_origin_since(repo: Option<&Path>, dir: &Path, since: i64, until: Instant) -> bool {
    let Some(branch) = git_out(repo, dir, &["symbolic-ref", "-q", "HEAD"], until) else {
        return false;
    };
    let Some(branch) = branch.trim().strip_prefix("refs/heads/").map(str::to_string) else {
        return false;
    };
    let remote = format!("refs/remotes/origin/{branch}");
    let log = ["reflog", "show", "--date=unix", "--format=%gd%x09%gs", "-n", "20", &remote];
    git_out(repo, dir, &log, until).is_some_and(|out| pushes_after(&out, since))
}

/// Whether `git reflog show --date=unix --format=%gd%x09%gs`'s output has a push after `since`.
fn pushes_after(reflog: &str, since: i64) -> bool {
    reflog.lines().any(|l| {
        let Some((at, what)) = l.split_once('\t') else { return false };
        let when = at.rsplit_once("@{").and_then(|(_, t)| t.strip_suffix('}'));
        what.starts_with("update by push")
            && when.and_then(|t| t.parse::<i64>().ok()).is_some_and(|t| t > since)
    })
}

/// The commits a turn made and the files they changed.
#[derive(Debug, Default, PartialEq)]
struct Made {
    /// Newest first.
    commits: Vec<String>,
    /// Relative to the session's folder, as the edit tools' are (`events_log::edited`).
    files: Vec<String>,
}

/// What's on `dir`'s HEAD since `from` that the repository's default branch doesn't have: a turn
/// that rebases or merges onto main brings main's commits into `from..HEAD`, and they aren't the
/// turn's. The default branch is the remote's (`origin/HEAD`), else a local main or master; on that
/// branch itself, nothing is left out, or a session committing there would show nothing.
fn made_since(repo: Option<&Path>, dir: &Path, from: &str, until: Instant) -> Option<Made> {
    let run = |args: &[&str]| git_out(repo, dir, args, until);
    // One call for where the session is, its branch and the default branch.
    let format = "--format=%(HEAD)%09%(refname)%09%(symref)";
    let refs = run(&["for-each-ref", format, "refs/remotes/origin/HEAD", "refs/heads/"])?;
    let prefix = run(&["rev-parse", "--show-prefix"])?;
    let range = format!("{from}..HEAD");
    let log = |not: Option<&str>| {
        let mut args = vec!["log", "--format=%x00%H", "--name-only", "-z", &range];
        args.extend(not);
        args.push("--");
        git_call(repo, dir, &args, until)
    };
    let not_base = base_ref(&refs).map(|b| format!("^{b}"));
    let out = commits_log(log(not_base.as_deref()), || match &not_base {
        Some(_) => log(None),
        None => Git::Failed,
    })?;
    Some(parse_made(&out, prefix.trim_end_matches('\n')))
}

/// The turn's `git log`, from how the one leaving the default branch out came out (`first`). A
/// default branch that's gone (an `origin/HEAD` left pointing nowhere) makes git say no, so it asks
/// again leaving nothing out. A log with no answer says nothing of the sort: in a big repository
/// asking again would count what a rebase brought in as the turn's, so that's no commits at all.
fn commits_log(first: Git, leaving_nothing_out: impl FnOnce() -> Git) -> Option<String> {
    let answer = match first {
        Git::Failed => leaving_nothing_out(),
        other => other,
    };
    match answer {
        Git::Out(out) => Some(out),
        Git::Failed | Git::NoAnswer => None,
    }
}

/// The default branch to leave out, from `for-each-ref`'s `%(HEAD)\t%(refname)\t%(symref)` lines
/// for `origin/HEAD` and the local branches; None when there's none, or it's the one checked out.
fn base_ref(refs: &str) -> Option<String> {
    let lines: Vec<(&str, &str, &str)> = refs
        .lines()
        .map(|l| {
            let mut f = l.split('\t');
            (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""))
        })
        .collect();
    let current = lines.iter().find(|l| l.0 == "*").map(|l| l.1);
    let local = |name: &str| lines.iter().any(|l| l.1 == format!("refs/heads/{name}"));
    let (base, name) = match lines.iter().find(|l| l.1 == "refs/remotes/origin/HEAD") {
        Some(&(_, _, target)) => {
            (target.to_string(), target.strip_prefix("refs/remotes/origin/")?.to_string())
        }
        None => {
            let name = ["main", "master"].into_iter().find(|n| local(n))?;
            (format!("refs/heads/{name}"), name.to_string())
        }
    };
    let checked_out = format!("refs/heads/{name}");
    (current != Some(checked_out.as_str())).then_some(base)
}

/// `git log --format=%x00%H --name-only -z`'s output: a NUL, a commit, a NUL, then its files, each
/// ending in a NUL, the first after a newline. Files are from the repository's top; `prefix` is
/// the session's folder in it (`rev-parse --show-prefix`).
fn parse_made(out: &str, prefix: &str) -> Made {
    let mut made = Made::default();
    let mut seen = std::collections::HashSet::new();
    let mut next_is_commit = false;
    for token in out.split('\0') {
        let token = token.trim_start_matches('\n');
        if token.is_empty() {
            next_is_commit = true;
        } else if std::mem::take(&mut next_is_commit) {
            made.commits.push(token.to_string());
        } else {
            let f = relative_to(prefix, token);
            if seen.insert(f.clone()) {
                made.files.push(f);
            }
        }
    }
    made
}

/// `path`, from the repository's top, as seen from its folder `prefix` (`git rev-parse
/// --show-prefix`: empty at the top, else ending in `/`).
fn relative_to(prefix: &str, path: &str) -> String {
    if let Some(inside) = path.strip_prefix(prefix) {
        return inside.to_string();
    }
    let here: Vec<&str> = prefix.split('/').filter(|s| !s.is_empty()).collect();
    let there: Vec<&str> = path.split('/').collect();
    let same = here.iter().zip(&there).take_while(|(a, b)| a == b).count();
    let up = "../".repeat(here.len() - same);
    format!("{up}{}", there[same..].join("/"))
}

/// What the status file says after a hook event.
#[derive(Debug, PartialEq)]
struct Entry {
    state: HookState,
    /// Why a "needs" session waits on the user (see `Reason`).
    reason: Option<Reason>,
    message: String,
    /// What a permission prompt asks to use and run (`Record::tool`, `Record::input`).
    tool: Option<String>,
    input: Option<String>,
    /// The subagent that asks (`Record::agent`).
    agent: Option<String>,
}

/// The longest input a record keeps, in characters: enough to read what a command does.
const INPUT_KEPT: usize = 400;

/// What a tool call's input asks for, in a line: a command (Claude's string, Codex's words), else
/// a path, URL or pattern, else the JSON itself. None when there is no input.
fn input_text(tool_input: &Value) -> Option<String> {
    let text = match tool_input {
        Value::Null => return None,
        Value::Object(o) => {
            let field = |k: &str| match o.get(k)? {
                Value::String(s) => Some(s.clone()),
                Value::Array(a) => {
                    Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                }
                _ => None,
            };
            ["command", "file_path", "path", "url", "pattern", "query"]
                .iter()
                .find_map(|k| field(k))
                .unwrap_or_else(|| tool_input.to_string())
        }
        other => other.to_string(),
    };
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then(|| text.chars().take(INPUT_KEPT).collect())
}

/// Tools that wait on the user's answers, so they count as "needs you", not "working". Claude's
/// questions can take several screens, and Codex's `request_user_input` up to three questions.
const QUESTION_TOOLS: [&str; 3] = ["AskUserQuestion", "ExitPlanMode", "request_user_input"];

/// The status a hook event writes, given the file as it stands (`prev`), or None to leave it.
fn entry_for(state_arg: HookState, v: &Value, prev: &Record) -> Option<Entry> {
    let tool = v["tool_name"].as_str().unwrap_or("");
    let entry = |state, reason, message: &str| Entry {
        state,
        reason,
        message: message.into(),
        tool: None,
        input: None,
        agent: None,
    };
    let (needs, asking) = (HookState::Needs, Some(Reason::Question));
    let event = v["hook_event_name"].as_str().unwrap_or("");
    Some(match event {
        // A subagent's own tool calls run the session's hooks (`agent_id` says whose). While the
        // last turn's end listed tasks (`prev.background`, carried until the next end, so a task
        // that has finished since, or a dev server that never does, still counts), they're
        // taken for those tasks' work, not a turn of the session's: the record stays as it is,
        // so at a usage limit the hour bounds them as it does any work left running, where
        // "working" would keep the session up until the subagent finished. A question too: a
        // background subagent's fails, with nothing on screen, and it carries on. Not over
        // "needs you": a call that isn't known to leave the prompt open (`still_asked`) is most
        // likely the answer, and keeping it would bring the prompt back once answered. With no
        // task listed
        // (a Claude Code that lists none), a call writes as any other.
        "PreToolUse" | "PostToolUse"
            if v["agent_id"].is_string()
                && prev.background.is_some()
                && prev.state != HookState::Needs =>
        {
            kept(prev)
        }
        "PreToolUse" if QUESTION_TOOLS.contains(&tool) => entry(needs, asking, &question(tool)),
        // Claude's prompts (it fires this for its questions and plans too) and Codex's approvals,
        // at the moment the prompt appears.
        "PermissionRequest" if QUESTION_TOOLS.contains(&tool) => {
            entry(needs, asking, &question(tool))
        }
        "PermissionRequest" => {
            let message = match v["tool_input"]["description"].as_str() {
                Some(d) => d.to_string(),
                None if tool.is_empty() => "Waiting for your approval".into(),
                None => format!("Waiting for your approval to use {tool}"),
            };
            Entry {
                tool: Some(tool).filter(|t| !t.is_empty()).map(str::to_string),
                input: input_text(&v["tool_input"]),
                agent: v["agent_id"].as_str().map(str::to_string),
                ..entry(needs, Some(Reason::Permission), &message)
            }
        }
        "Notification" => {
            let message = v["message"].as_str().unwrap_or("");
            match v["notification_type"].as_str() {
                Some("auth_success") => return None,
                Some("idle_prompt") => entry(HookState::Done, None, message),
                _ if message.contains("waiting for your input") => {
                    entry(HookState::Done, None, message)
                }
                // Claude sends this 6 s after any prompt it still waits on, questions and plans
                // included, and versions without PermissionRequest send only this. So it keeps what
                // an earlier hook said the session waits for.
                Some("permission_prompt") if prev.state == HookState::Needs => Entry {
                    state: needs,
                    reason: prev.reason.or(asking),
                    message: Some(prev.message.as_str())
                        .filter(|m| !m.is_empty())
                        .unwrap_or(message)
                        .into(),
                    tool: prev.tool.clone(),
                    input: prev.input.clone(),
                    agent: prev.agent.clone(),
                },
                Some("permission_prompt") => entry(needs, Some(Reason::Permission), message),
                _ => entry(needs, asking, message),
            }
        }
        // Claude starts its session again after compacting, also in the middle of a turn: keep
        // the state rather than calling a working session idle.
        "SessionStart" if v["source"] == "compact" && prev.state != HookState::Unknown => {
            kept(prev)
        }
        // A message waits then for the user's next prompt: Codex holds its queue, and taskman
        // tells a Claude session of none (`App::message_step`).
        "Interrupt" => entry(state_arg, Some(Reason::Stopped), ""),
        _ => entry(state_arg, None, ""),
    })
}

/// What the record says now, written again as it is.
fn kept(prev: &Record) -> Entry {
    Entry {
        state: prev.state,
        reason: prev.reason,
        message: prev.message.clone(),
        tool: prev.tool.clone(),
        input: prev.input.clone(),
        agent: prev.agent.clone(),
    }
}

fn question(tool: &str) -> String {
    let cli = if tool == "request_user_input" { "Codex" } else { "Claude" };
    format!("{cli} is asking you a question")
}

/// The status file's record (see `status_file`). `name` is the session's `--name`; `run` adds
/// `reason` to a "needs" record and `launch`, the start of the session the hook belongs to.
pub fn status_record(
    state: HookState,
    session_id: Option<&str>,
    name: Option<&str>,
    message: &str,
    ts: i64,
) -> Record {
    Record {
        state,
        session_id: session_id.map(str::to_string),
        name: name.map(str::to_string),
        message: message.into(),
        ts,
        ..Record::default()
    }
}

fn touch(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, crate::util::now().to_string());
}

/// Tracker tools: any MCP tool whose name mentions Jira, Atlassian or Linear, or a GitHub one
/// about issues, or a Jira CLI or `gh issue`.
fn touches_jira(tool: &str, command: &str) -> bool {
    let t = tool.to_lowercase();
    t.contains("jira")
        || t.contains("atlassian")
        || t.contains("linear")
        || (t.contains("github") && t.contains("issue"))
        || (tool == "Bash"
            && (command.contains("acli ")
                || command.contains("gh issue")
                || command.split_whitespace().next() == Some("jira")))
}

/// GitHub MCP tools, pushes, and gh commands that read or change PRs and CI.
fn touches_github(tool: &str, command: &str) -> bool {
    tool.to_lowercase().contains("github")
        || (tool == "Bash"
            && ["git push", "gh pr", "gh run", "gh workflow", "gh api", "gh issue"]
                .iter()
                .any(|c| command.contains(c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ENG-52's session in acme, as the TUI tells its hooks of it.
    fn eng_52(cli: Cli) -> Session<'static> {
        Session {
            ticket: "ENG-52",
            status: Path::new("/state/taskman/status/acme-1f/ENG-52.json"),
            cwd: Path::new("/src/acme-ENG-52"),
            repo: Path::new("/src/acme"),
            name: "ENG-52",
            launch: "41-7",
            cli,
            version: None,
        }
    }

    /// A sandboxed session's hooks are told its outbox, through the shell as it was, and the
    /// status line its outbox and start; nothing of the state folder, its clone's record or
    /// taskman's programs, which it has no use for in its jail.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sandboxed_hook_is_told_its_outbox() {
        let dir = crate::store::scratch::dir().join("told o'outbox");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("taskman");
        std::fs::write(&exe, "#!/bin/sh\nprintf '%s\\0' \"$@\"\n").unwrap();
        std::fs::set_permissions(&exe, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let policy = crate::sandbox::launch::tests::policy();
        let session = eng_52(Cli::Claude);
        let json = sandboxed_settings_json(&exe, &dir, &session, &policy);
        let v: Value = serde_json::from_str(&json.unwrap()).unwrap();
        let run = |command: &str| -> Vec<String> {
            let out = std::process::Command::new("/bin/sh").args(["-c", command]).output();
            let out = String::from_utf8(out.unwrap().stdout).unwrap();
            out.split_terminator('\0').map(String::from).collect()
        };
        let args = run(v["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap());
        assert_eq!(
            args[..3],
            ["sandbox-hook".to_string(), dir.display().to_string(), "done".into()]
        );
        for word in ["--record", "--git", "--bwrap"] {
            assert!(!args.iter().any(|a| a == word), "{args:?}");
        }
        let told = Told::parse(&args[3..]).unwrap();
        assert_eq!((told.status, told.launch.as_deref()), (session.status.into(), Some("41-7")));
        let line = run(v["statusLine"]["command"].as_str().unwrap());
        assert_eq!(
            line,
            ["statusline", "--outbox", &dir.display().to_string(), "--launch", "41-7"]
        );
    }

    /// A sandboxed session's hook that fails fails as a plain error, never as exit 2, which
    /// Claude Code reads as blocking: a taskman too old to know `sandbox-hook` exits 2.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sandboxed_hook_that_fails_exits_1() {
        let dir = crate::store::scratch::dir().join("old taskman's $HOME");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("taskman");
        std::fs::write(&exe, "#!/bin/sh\necho \"unknown command: $1\" >&2\nexit 2\n").unwrap();
        std::fs::set_permissions(&exe, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let policy = crate::sandbox::launch::tests::policy();
        let session = eng_52(Cli::Claude);
        let json = sandboxed_settings_json(&exe, &dir, &session, &policy);
        let v: Value = serde_json::from_str(&json.unwrap()).unwrap();
        for event in ["SessionStart", "PreToolUse", "UserPromptSubmit", "Stop"] {
            let command = v["hooks"][event][0]["hooks"][0]["command"].as_str().unwrap();
            let out = std::process::Command::new("/bin/sh").args(["-c", command]).output();
            assert_eq!(out.unwrap().status.code(), Some(1), "{event}: {command}");
        }
        // Nor does it start without what its command line must say.
        use std::os::unix::ffi::OsStrExt;
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/state/\xff"));
        let unsaid = sandboxed_settings_json(&exe, odd, &session, &policy);
        assert!(unsaid.unwrap_err().contains("isn't text"), "a state folder that isn't text");
        let unsaid = sandboxed_settings_json(odd, &dir, &session, &policy);
        assert!(unsaid.unwrap_err().contains("isn't text"), "a taskman that isn't text");
        // Nor with a path its sandbox's settings can't name.
        let mut odd = policy.clone();
        odd.cage.cfg = "/srv/a*".into();
        let unsaid = sandboxed_settings_json(&exe, &dir, &session, &odd);
        assert!(unsaid.unwrap_err().contains("can't hold"));
    }

    /// What `eng_52`'s hooks are told after `hook <state>`, but for the CLI.
    const TOLD: &str = " --status '/state/taskman/status/acme-1f/ENG-52.json' \
                        --cwd '/src/acme-ENG-52' --repo '/src/acme' --name 'ENG-52' --launch '41-7'";

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    /// `git args` in `dir`, as a user who commits.
    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(crate::git::NO_UPKEEP)
            .args(["-c", "user.name=Tester", "-c", "user.email=tester@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// By when a unit test's turn's end has its git calls over.
    fn stop_by() -> Instant {
        Instant::now() + stop_deadline(None)
    }

    /// A hook event as `run` gives it to a Claude session: its message, then its turn.
    fn hook_in(status: &Path, v: &Value, dir: Option<&Path>) {
        log_message(status, v);
        log_turn(status, v, None, dir, stop_by());
    }

    /// The turns in the log beside the status file `status`, newest first.
    fn turns(status: &Path) -> Vec<events_log::Turn> {
        entries(status)
            .into_iter()
            .filter_map(|e| match e {
                events_log::Entry::Turn(t) => Some(t),
                events_log::Entry::Message(_) => None,
            })
            .collect()
    }

    /// The messages in that log, newest first.
    fn messages(status: &Path) -> Vec<events_log::Message> {
        entries(status)
            .into_iter()
            .filter_map(|e| match e {
                events_log::Entry::Message(m) => Some(m),
                events_log::Entry::Turn(_) => None,
            })
            .collect()
    }

    fn entries(status: &Path) -> Vec<events_log::Entry> {
        events_log::read_entries(&events_log::log_path(status))
    }

    /// Only a turn's end says how many tasks its CLI still runs, as Claude Code's Stop hook
    /// lists them, and only the next one's says otherwise: every hook's record between keeps
    /// the count, for the same start of the CLI.
    #[test]
    fn a_turns_end_notes_the_tasks_its_cli_still_runs() {
        let (claude, none, start) = (Some(Cli::Claude), Record::default(), Some("41-7"));
        let listed = recorded("claude-stop-background.json");
        assert_eq!(background(claude, &listed, start, &none), Some(1));
        // None written for none: an empty list, no list (an older Claude Code), or what isn't
        // one.
        assert_eq!(background(claude, &recorded("claude-stop.json"), start, &none), None);
        let stop = |tasks: Value| json!({ "hook_event_name": "Stop", "background_tasks": tasks });
        assert_eq!(background(claude, &json!({ "hook_event_name": "Stop" }), start, &none), None);
        for odd in [json!("two"), json!(2), json!({ "id": "a1" }), Value::Null] {
            assert_eq!(background(claude, &stop(odd.clone()), start, &none), None, "{odd}");
        }
        // Every entry counts, whatever it says of itself.
        let entries = stop(json!([{ "status": "completed" }, 7, null]));
        assert_eq!(background(claude, &entries, start, &none), Some(3));
        // Codex's Stop says nothing of them, nor does a session that names no CLI.
        assert_eq!(background(Some(Cli::Codex), &listed, start, &none), None);
        assert_eq!(background(None, &listed, start, &none), None);

        // Between two ends every record keeps what the first said, whatever it is and whatever
        // it lists itself: a subagent's own tool calls (recorded), the reminder that the session
        // waits, the prompt that hands a task's result back.
        let ended = Record {
            background: Some(2),
            state: HookState::Done,
            launch: Some("41-7".into()),
            ..Record::default()
        };
        assert_eq!(
            background(claude, &recorded("claude-subagent-pre-tool.json"), start, &ended),
            Some(2)
        );
        let events = [
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
            "Notification",
            "PermissionRequest",
            "SubagentStop",
            "SessionEnd",
        ];
        for event in events {
            let v = json!({ "hook_event_name": event, "background_tasks": [{ "id": "a1" }] });
            assert_eq!(background(claude, &v, start, &ended), Some(2), "{event}");
            assert_eq!(background(claude, &v, start, &none), None, "{event}");
            // Another start of the CLI has none of the last one's tasks, nor a session that
            // doesn't say which start it is.
            assert_eq!(background(claude, &v, Some("41-8"), &ended), None, "{event}");
            assert_eq!(background(claude, &v, None, &ended), None, "{event}");
        }
        // The next end says anew: fewer, or none.
        assert_eq!(background(claude, &listed, start, &ended), Some(1));
        assert_eq!(background(claude, &recorded("claude-stop.json"), start, &ended), None);
    }

    /// A hook's input recorded from a real CLI and trimmed to mock names.
    fn recorded(file: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks").join(file);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// A status file for a test named `name`, in a scratch folder with no log yet.
    fn scratch_status(name: &str) -> PathBuf {
        let dir = crate::store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("status/acme/ENG-52.json")
    }

    #[test]
    fn a_send_that_reached_a_session_writes_one_line() {
        let status = scratch_status("hook-send");
        hook_in(&status, &recorded("claude-send.json"), None);
        let logged = messages(&status);
        assert_eq!(logged.len(), 1, "{logged:?}");
        let m = &logged[0];
        assert_eq!(m.dir, events_log::Direction::Out);
        assert_eq!(m.peer.as_deref(), Some("ENG-53"));
        assert_eq!(m.text, "Rebase on main when ENG-52 merges.");
        assert!(!m.during);
    }

    #[test]
    fn what_never_reached_a_session_writes_nothing() {
        for file in [
            // Before the tool ran: it may yet fail.
            "claude-send-before.json",
            "claude-send-failed.json",
            "claude-idle-subscription.json",
            "claude-send-to-subagent.json",
            "claude-idle-notice.json",
            "claude-user-prompt.json",
            "codex-user-prompt.json",
            "codex-bash.json",
        ] {
            let status = scratch_status("hook-no-send");
            hook_in(&status, &recorded(file), None);
            assert!(entries(&status).is_empty(), "{file}");
        }
    }

    #[test]
    fn a_subagents_send_counts_as_its_sessions() {
        let status = scratch_status("hook-subagent-send");
        let v = recorded("claude-send-from-subagent.json");
        assert!(v["agent_id"].is_string(), "the recording is a subagent's");
        hook_in(&status, &v, None);
        assert_eq!(messages(&status)[0].text, "The build passes on main.");
    }

    #[test]
    fn a_message_from_another_session_writes_one_line() {
        let status = scratch_status("hook-received");
        hook_in(&status, &recorded("claude-received.json"), None);
        let logged = messages(&status);
        assert_eq!(logged.len(), 1);
        let m = &logged[0];
        assert_eq!(m.dir, events_log::Direction::In);
        assert_eq!(m.peer.as_deref(), Some("lead"));
        assert_eq!(m.text, "Fix the lint failure.");
        assert!(!m.during, "no turn was under way");
    }

    #[test]
    fn a_message_during_a_turn_says_so_and_doesnt_start_one() {
        let dir = crate::store::scratch::dir().join("hook-during");
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("acme");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
        let status = dir.join("status/acme/ENG-52.json");
        let hook = |v: Value| hook_in(&status, &v, Some(&repo));
        let start = events_log::read_pending(&events_log::pending_path(&status));
        assert_eq!(start.head, None);

        hook(recorded("claude-user-prompt.json"));
        let noted = events_log::read_pending(&events_log::pending_path(&status));
        hook(recorded("claude-received.json"));
        assert!(messages(&status)[0].during, "a turn was under way");
        // It's the same turn: the commit it started from stays.
        let after = events_log::read_pending(&events_log::pending_path(&status));
        assert_eq!((after.head.clone(), after.since), (noted.head, noted.since));

        // After its end, a message comes to a session with nothing under way.
        hook(json!({ "hook_event_name": "Stop", "last_assistant_message": "Done." }));
        hook(recorded("claude-received.json"));
        assert!(!messages(&status)[0].during);
        // ... and an interrupted turn fires no Stop, so the next one reads as during. Known, and
        // said in docs/design.md: Esc fires no hook at all.
        hook(recorded("claude-user-prompt.json"));
        hook(recorded("claude-received.json"));
        assert!(messages(&status)[0].during);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reply_by_address_names_who_it_answers_and_never_the_address() {
        let status = scratch_status("hook-reply");
        let log = events_log::log_path(&status);
        // An address it has heard nothing from.
        hook_in(&status, &recorded("claude-send-by-address.json"), None);
        assert_eq!(messages(&status)[0].peer, None);
        assert_eq!(messages(&status)[0].label(), "a session");
        // Once a message came from there, a reply takes the name it gave.
        hook_in(&status, &recorded("claude-received.json"), None);
        hook_in(&status, &recorded("claude-send-by-address.json"), None);
        assert_eq!(messages(&status)[0].peer.as_deref(), Some("lead"));
        // The address is kept only where a message came from, for this lookup.
        let text = std::fs::read_to_string(&log).unwrap();
        let out: Vec<&str> = text.lines().filter(|l| l.contains(r#""dir":"out""#)).collect();
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|l| !l.contains("uds:")), "{out:?}");
    }

    /// `repo`, a clone of a bare origin on branch `eng-52` with a commit to push.
    fn cloned(dir: &Path) -> PathBuf {
        let _ = std::fs::remove_dir_all(dir);
        let origin = dir.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "--bare"]);
        let repo = dir.join("acme");
        git_in(dir, &["clone", "-q", origin.to_str().unwrap(), repo.to_str().unwrap()]);
        git_in(&repo, &["checkout", "-q", "-b", "eng-52"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        repo
    }

    /// A turn's git calls in the main checkout (an agent's folder) use the repository's own git
    /// folder. A `commondir` added to it, naming a folder that holds none of the repository's
    /// commits, takes nothing from the turn's line (`git::command_in`).
    #[test]
    fn a_turns_git_calls_never_follow_a_redirected_git_folder() {
        let dir = crate::store::scratch::dir().join("hook-redirected");
        let repo = cloned(&dir);
        let from = git_in(&repo, &["rev-parse", "HEAD"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let made = git_in(&repo, &["rev-parse", "HEAD"]);
        // A common folder beside it, as a session could make one: the repository's branches (git
        // reads those through the pointer whatever it's told) and no objects.
        let other = dir.join("other-common");
        std::fs::create_dir_all(other.join("objects")).unwrap();
        std::os::unix::fs::symlink(repo.join(".git/refs"), other.join("refs")).unwrap();
        std::fs::write(repo.join(".git/commondir"), format!("{}\n", other.display())).unwrap();
        let turn = made_since(None, &repo, &from, Instant::now() + stop_deadline(None)).unwrap();
        assert_eq!(turn.commits, [made]);
        // The pointer was live: git left to follow it finds no commit there to list.
        let plain = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["log", "--format=%H", "-1"])
            .output()
            .unwrap();
        assert!(!plain.status.success(), "{}", String::from_utf8_lossy(&plain.stdout));
    }

    /// A turn in `repo` that began a few seconds ago, for what `run` does in it to count as after
    /// its start, as a second is all the reflog tells apart. Says whether it came out on origin.
    fn turn_on_origin(status: &Path, repo: &Path, run: &dyn Fn()) -> bool {
        let pending = events_log::pending_path(status);
        let start = crate::util::now() - 5;
        events_log::note_start(&pending, &head(None, repo).unwrap(), start).unwrap();
        run();
        log_turn(status, &json!({ "hook_event_name": "Stop" }), None, Some(repo), stop_by());
        turns(status)[0].on_origin
    }

    #[test]
    fn a_turn_says_its_branch_reached_origin_from_what_git_recorded() {
        let dir = crate::store::scratch::dir().join("hook-on-origin");
        let repo = cloned(&dir);
        let status = dir.join("status/acme/ENG-52.json");
        let turn = |repo: &Path, run: &dyn Fn()| turn_on_origin(&status, repo, run);
        // Nothing, a dry run, and only the words.
        assert!(!turn(&repo, &|| {}));
        assert!(!turn(&repo, &|| {
            git_in(&repo, &["push", "-q", "--dry-run", "-u", "origin", "eng-52"]);
        }));
        assert!(!turn(&repo, &|| {
            git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "git push origin eng-52"]);
        }));
        // A real one, with no upstream set.
        assert!(turn(&repo, &|| {
            git_in(&repo, &["push", "-q", "origin", "eng-52"]);
        }));

        // A fetch moves the same ref, in a clone that has pushed nothing, and isn't a push.
        let origin = dir.join("origin.git");
        let fetcher = dir.join("fetcher");
        git_in(&dir, &["clone", "-q", origin.to_str().unwrap(), fetcher.to_str().unwrap()]);
        git_in(&fetcher, &["checkout", "-q", "eng-52"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "more"]);
        git_in(&repo, &["push", "-q", "origin", "eng-52"]);
        assert!(!turn(&fetcher, &|| {
            git_in(&fetcher, &["fetch", "-q", "origin"]);
        }));
        let ref_log = ["reflog", "show", "--format=%gs", "-n", "1", "refs/remotes/origin/eng-52"];
        let moved = git_in(&fetcher, &ref_log);
        assert!(moved.starts_with("fetch"), "{moved}");

        // A push to another branch, which this one's reflog doesn't show, is missed, not claimed.
        assert!(!turn(&fetcher, &|| {
            git_in(&fetcher, &["checkout", "-q", "-b", "side"]);
            git_in(&fetcher, &["push", "-q", "origin", "side:other"]);
        }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Why the row says "on origin", not "pushed": git records that the branch got there, and
    /// worktrees share that record, so a push nobody in this session made counts.
    #[test]
    fn a_push_from_another_checkout_counts_too() {
        let dir = crate::store::scratch::dir().join("hook-other-checkout");
        let main = cloned(&dir);
        let worktree = dir.join("acme-ENG-53");
        let wt = worktree.to_str().unwrap();
        git_in(&main, &["worktree", "add", "-q", "-b", "feat/eng-53", wt]);
        git_in(&worktree, &["commit", "-q", "--allow-empty", "-m", "work"]);
        let status = dir.join("status/acme/ENG-53.json");
        // The session in the worktree pushes nothing; the main checkout pushes its branch.
        assert!(turn_on_origin(&status, &worktree, &|| {
            git_in(&main, &["push", "-q", "origin", "feat/eng-53"]);
        }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An interrupt fires no hook, so the turn after one counts from the interrupted one's start.
    #[test]
    fn a_turn_after_an_interrupt_counts_from_the_interrupted_ones_start() {
        let dir = crate::store::scratch::dir().join("hook-interrupted");
        let repo = cloned(&dir);
        let status = dir.join("status/acme/ENG-52.json");
        let pending = events_log::pending_path(&status);
        let long_ago = crate::util::now() - 3600;
        events_log::note_start(&pending, &head(None, &repo).unwrap(), long_ago).unwrap();
        // Interrupted; then a push; then the next prompt, which keeps the older start.
        git_in(&repo, &["push", "-q", "origin", "eng-52"]);
        log_turn(
            &status,
            &json!({ "hook_event_name": "UserPromptSubmit" }),
            None,
            Some(&repo),
            stop_by(),
        );
        assert_eq!(events_log::read_pending(&pending).since, Some(long_ago));
        log_turn(&status, &json!({ "hook_event_name": "Stop" }), None, Some(&repo), stop_by());
        assert!(turns(&status)[0].on_origin);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pushes_are_read_from_the_reflog() {
        let log = "origin/eng-52@{200}\tupdate by push\n\
                   origin/eng-52@{150}\tfetch origin: forced-update\n\
                   origin/eng-52@{100}\tupdate by push\n";
        assert!(pushes_after(log, 199));
        assert!(pushes_after(log, 101));
        assert!(!pushes_after(log, 200), "in the second it started: neither turn's, not both");
        assert!(!pushes_after(log, 201), "before the turn");
        let fetched = "origin/eng-52@{200}\tfetch origin: fast-forward\n";
        assert!(!pushes_after(fetched, 0));
        assert!(!pushes_after("", 0));
        assert!(!pushes_after("junk\nno tab here\na@{x}\tupdate by push\n", 0));
    }

    #[test]
    fn a_turns_end_stops_asking_git_at_its_limit() {
        let dir = crate::store::scratch::dir().join("hook-limit");
        let repo = cloned(&dir);
        let from = head(None, &repo).unwrap();
        let later = Instant::now() + stop_deadline(None);
        git_in(&repo, &["push", "-q", "origin", "eng-52"]);
        assert!(reached_origin_since(None, &repo, 0, later));
        assert!(made_since(None, &repo, &from, later).is_some());
        // No time left: no call, nothing claimed, and the line goes in without it.
        let gone = Instant::now();
        assert!(git_out(None, &repo, &["status"], gone).is_none());
        assert!(!reached_origin_since(None, &repo, 0, gone));
        assert!(made_since(None, &repo, &from, gone).is_none());
        assert!(head_by(None, &repo, gone).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_log_that_said_no_is_asked_again() {
        let out = || Git::Out("all".to_string());
        let never = || -> Git { panic!("asked again") };
        assert_eq!(commits_log(Git::Out("own".into()), never).as_deref(), Some("own"));
        assert_eq!(commits_log(Git::Failed, out).as_deref(), Some("all"), "the base is gone");
        assert_eq!(commits_log(Git::Failed, || Git::Failed), None);
        assert_eq!(commits_log(Git::Failed, || Git::NoAnswer), None);
        // Too slow to answer: nothing says the base is gone, so nothing counts its commits.
        assert_eq!(commits_log(Git::NoAnswer, never), None);
    }

    #[test]
    fn a_cli_with_no_messages_logs_none() {
        assert!(logs_messages(Some("Claude")));
        assert!(!logs_messages(Some("Codex")));
        assert!(logs_messages(None), "a session an older taskman started");
    }

    #[test]
    fn a_turn_outside_a_branch_or_a_remote_reaches_no_origin() {
        let later = || Instant::now() + stop_deadline(None);
        let dir = crate::store::scratch::dir().join("hook-no-remote");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!reached_origin_since(None, &dir, 0, later()), "not a repository");
        git_in(&dir, &["init", "-q"]);
        git_in(&dir, &["commit", "-q", "--allow-empty", "-m", "start"]);
        assert!(!reached_origin_since(None, &dir, 0, later()), "no remote");
        git_in(&dir, &["checkout", "-q", "--detach"]);
        assert!(!reached_origin_since(None, &dir, 0, later()), "no branch");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn logs_each_turn_with_its_edits_and_commits() {
        let dir = crate::store::scratch::dir().join("hook-turns");
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("acme");
        std::fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
        let status = dir.join("status/acme/ENG-52.json");
        let cwd = repo.display().to_string();
        let hook = |v: Value| {
            log_turn(&status, &v, None, v["cwd"].as_str().map(Path::new), stop_by());
        };
        let edit = |file: &str| {
            json!({ "hook_event_name": "PostToolUse", "cwd": cwd, "tool_name": "Edit",
                "tool_input": { "file_path": repo.join(file).display().to_string() } })
        };

        hook(json!({ "hook_event_name": "UserPromptSubmit", "cwd": cwd, "prompt": "fix it" }));
        hook(edit("src/main.rs"));
        hook(json!({ "hook_event_name": "PostToolUse", "cwd": cwd, "tool_name": "Bash",
            "tool_input": { "command": "cargo test" } }));
        hook(edit("src/main.rs"));
        // The edited file, committed, and one a formatter wrote, which no edit tool named.
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(repo.join("src/fmt.rs"), "\n").unwrap();
        git_in(&repo, &["add", "-A"]);
        git_in(&repo, &["commit", "-q", "-m", "one"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let newest = git_in(&repo, &["rev-parse", "HEAD"]);
        hook(json!({ "hook_event_name": "Stop", "cwd": cwd, "session_id": "5f0c",
            "last_assistant_message": "Fixed the lint failure." }));
        let logged = turns(&status);
        assert_eq!(logged.len(), 1);
        let t = &logged[0];
        assert_eq!(
            (t.message.as_str(), t.files.as_slice()),
            ("Fixed the lint failure.", &["src/main.rs".to_string(), "src/fmt.rs".into()][..])
        );
        assert_eq!((t.commits.len(), t.commits[0].as_str()), (2, newest.as_str()));
        assert_eq!(t.session_id.as_deref(), Some("5f0c"));
        let left = events_log::read_pending(&events_log::pending_path(&status));
        assert_eq!((left.head, left.after_stop), (Some(newest), true));

        // A Stop hook of the user's own kept Claude going, with no prompt: what it commits then is
        // the next Stop's.
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "more"]);
        hook(json!({ "hook_event_name": "Stop", "cwd": cwd, "stop_hook_active": true,
            "last_assistant_message": "Also did more." }));
        let t = &turns(&status)[0];
        assert_eq!((t.message.as_str(), t.commits.len()), ("Also did more.", 1));
        // ... while a prompt starts from where it is: a commit of the user's between turns isn't
        // the session's.
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "by hand"]);
        hook(json!({ "hook_event_name": "UserPromptSubmit", "cwd": cwd }));
        hook(json!({ "hook_event_name": "Stop", "cwd": cwd, "last_assistant_message": "" }));
        assert_eq!(turns(&status)[0].commits.len(), 0);

        // An interrupted turn fires no Stop: its edits go into the next turn's line, which
        // counts commits from where the interrupted one started.
        hook(json!({ "hook_event_name": "UserPromptSubmit", "cwd": cwd }));
        hook(edit("a.rs"));
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "three"]);
        hook(json!({ "hook_event_name": "UserPromptSubmit", "cwd": cwd }));
        hook(edit("b.rs"));
        hook(json!({ "hook_event_name": "Stop", "cwd": cwd, "last_assistant_message": "" }));
        let t = &turns(&status)[0];
        assert_eq!(
            (t.files.clone(), t.commits.len()),
            (vec!["a.rs".to_string(), "b.rs".into()], 1)
        );

        // A turn outside a repository.
        let elsewhere = dir.join("plain");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let cwd = elsewhere.display().to_string();
        hook(json!({ "hook_event_name": "UserPromptSubmit", "cwd": cwd }));
        hook(json!({ "hook_event_name": "Stop", "cwd": cwd, "last_assistant_message": "Done." }));
        let t = &turns(&status)[0];
        assert_eq!((t.message.as_str(), t.commits.len(), t.file_count()), ("Done.", 0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rebase_or_merge_onto_main_credits_only_the_turns_own_commits() {
        let dir = crate::store::scratch::dir().join("hook-rebase");
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("acme");
        std::fs::create_dir_all(&repo).unwrap();
        let status = dir.join("status/acme/ENG-52.json");
        let commit = |file: &str| {
            std::fs::write(repo.join(file), file).unwrap();
            git_in(&repo, &["add", file]);
            git_in(&repo, &["commit", "-q", "-m", file]);
        };
        git_in(&repo, &["init", "-q", "-b", "main"]);
        commit("start.rs");
        git_in(&repo, &["checkout", "-q", "-b", "eng-52"]);
        commit("feature.rs");
        git_in(&repo, &["checkout", "-q", "main"]);
        commit("upstream-1.rs");
        commit("upstream-2.rs");
        git_in(&repo, &["checkout", "-q", "eng-52"]);
        // The session works in its worktree; its shell's `cd` elsewhere doesn't move the range.
        let elsewhere = dir.join("elsewhere").display().to_string();
        let hook = |v: Value| log_turn(&status, &v, None, Some(&repo), stop_by());
        let turn = |run: &dyn Fn()| {
            hook(json!({ "hook_event_name": "UserPromptSubmit", "cwd": elsewhere }));
            run();
            hook(json!({ "hook_event_name": "Stop", "cwd": elsewhere }));
            let t = turns(&status).remove(0);
            (t.commit_count(), t.files)
        };

        // On a local main, no remote: the rebased commit is the turn's, main's aren't.
        let rebase = || {
            git_in(&repo, &["rebase", "-q", "main"]);
        };
        assert_eq!(turn(&rebase), (1, vec!["feature.rs".to_string()]));

        // With a remote, its default branch: a merge brings in only the merge commit.
        let main = git_in(&repo, &["rev-parse", "main"]);
        git_in(&repo, &["checkout", "-q", "main"]);
        commit("upstream-3.rs");
        let advanced = git_in(&repo, &["rev-parse", "main"]);
        git_in(&repo, &["update-ref", "refs/remotes/origin/main", &advanced]);
        git_in(&repo, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
        git_in(&repo, &["checkout", "-q", "eng-52"]);
        // The local main is behind; only the remote's counts.
        git_in(&repo, &["branch", "-q", "-f", "main", &main]);
        let merge = || {
            git_in(&repo, &["merge", "-q", "--no-edit", "origin/main"]);
        };
        assert_eq!(turn(&merge), (1, vec![]));

        // On the default branch itself, everything since the prompt is the turn's.
        git_in(&repo, &["checkout", "-q", "main"]);
        let work = || {
            commit("on-main-1.rs");
            commit("on-main-2.rs");
        };
        let (count, files) = turn(&work);
        assert_eq!((count, files.len()), (2, 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_default_branch_left_out() {
        let refs = |lines: &[&str]| lines.join("\n");
        let origin = " \trefs/remotes/origin/HEAD\trefs/remotes/origin/trunk";
        assert_eq!(
            base_ref(&refs(&[origin, "*\trefs/heads/eng-52\t", " \trefs/heads/main\t"])),
            Some("refs/remotes/origin/trunk".into())
        );
        assert_eq!(base_ref(&refs(&[origin, "*\trefs/heads/trunk\t"])), None, "on it");
        assert_eq!(
            base_ref(&refs(&[" \trefs/heads/master\t", "*\trefs/heads/eng-52\t"])),
            Some("refs/heads/master".into())
        );
        assert_eq!(base_ref(&refs(&["*\trefs/heads/main\t"])), None);
        assert_eq!(base_ref(&refs(&["*\trefs/heads/eng-52\t"])), None, "no default branch");
        assert_eq!(base_ref(""), None);
    }

    #[test]
    fn a_turns_commits_and_their_files() {
        let out = "\0aaa\0\nsrc/a.rs\0b c.rs\0\0bbb\0\0ccc\0\nsrc/a.rs\0";
        assert_eq!(
            parse_made(out, ""),
            Made {
                commits: vec!["aaa".into(), "bbb".into(), "ccc".into()],
                files: vec!["src/a.rs".into(), "b c.rs".into()],
            }
        );
        assert_eq!(parse_made(out, "src/").files, ["a.rs", "../b c.rs"]);
        assert_eq!(parse_made("", ""), Made::default());
    }

    #[test]
    fn the_sessions_folder_is_where_taskman_started_it() {
        let v = json!({ "cwd": "/src/acme-other" });
        let started = Some("/src/acme-ENG-52".into());
        assert_eq!(session_dir(started, &v), Some("/src/acme-ENG-52".into()));
        assert_eq!(session_dir(Some("".into()), &v), Some("/src/acme-other".into()));
        assert_eq!(session_dir(None, &v), Some("/src/acme-other".into()));
    }

    #[test]
    fn committed_files_are_relative_to_the_sessions_folder() {
        assert_eq!(relative_to("", "src/a.rs"), "src/a.rs");
        assert_eq!(relative_to("crates/app/", "crates/app/src/a.rs"), "src/a.rs");
        assert_eq!(relative_to("crates/app/", "crates/lib/b.rs"), "../lib/b.rs");
        assert_eq!(relative_to("crates/app/", "README.md"), "../../README.md");
        assert_eq!(relative_to("app/", "application.rs"), "../application.rs");
    }

    #[test]
    fn detects_tools_that_change_panels() {
        assert!(touches_jira("mcp__plugin_atlassian_atlassian__addOrEditJiraIssueComment", ""));
        assert!(touches_jira("mcp__jira__jira_add_comment", ""));
        assert!(touches_jira("mcp__claude_ai_Linear__create_comment", ""));
        assert!(!touches_jira("Bash", "git status"));
        // GitHub Issues as the tracker.
        assert!(touches_jira("Bash", "gh issue comment 12 --body done"));
        assert!(touches_jira("mcp__github__add_issue_comment", ""));
        assert!(!touches_jira("mcp__github__create_pull_request", ""));
        assert!(touches_github("Bash", "git push -u origin HEAD"));
        assert!(touches_github("Bash", "cd x && gh pr create --fill"));
        assert!(touches_github("mcp__github__create_pull_request", ""));
        assert!(!touches_github("Read", ""));
    }

    /// The entry a hook event writes over the record `prev`, as (state, reason, message) the
    /// way the file spells them.
    fn after(
        state_arg: &str,
        event: &Value,
        prev: &Value,
    ) -> Option<(String, Option<&'static str>, String)> {
        let prev = status_file::parse(&prev.to_string()).unwrap_or_default();
        let e = entry_for(HookState::from_word(state_arg), event, &prev)?;
        let state = serde_json::to_value(e.state).unwrap().as_str().unwrap().to_string();
        let reason = e.reason.map(|r| match r {
            Reason::Permission => "permission",
            Reason::Stopped => "stopped",
            Reason::Question => "question",
        });
        Some((state, reason, e.message))
    }

    fn written(state_arg: &str, event: &Value, prev: &Value) -> Value {
        let (state, reason, message) = after(state_arg, event, prev).unwrap();
        let mut v = json!({ "state": state, "message": message });
        if let Some(r) = reason {
            v["reason"] = json!(r);
        }
        v
    }

    /// A turn Codex's user stopped reads apart from one that finished, until the next prompt.
    #[test]
    fn a_stopped_turn_says_so() {
        let stopped = written(
            "done",
            &json!({ "hook_event_name": "Interrupt" }),
            &json!({ "state": "working" }),
        );
        assert_eq!(
            (stopped["state"].as_str(), stopped["reason"].as_str()),
            (Some("done"), Some("stopped"))
        );
        let next = written("working", &json!({ "hook_event_name": "UserPromptSubmit" }), &stopped);
        assert_eq!(next["reason"], Value::Null);
    }

    #[test]
    fn questions_wait_on_the_user_until_answered() {
        // Claude 2.1.296: a three-question AskUserQuestion fires PreToolUse, PermissionRequest at
        // once and Notification(permission_prompt) 6 s later; nothing per answer; PostToolUse
        // on submit.
        let ask = |event: &str| json!({ "hook_event_name": event, "tool_name": "AskUserQuestion" });
        let s = written("working", &ask("PreToolUse"), &Value::Null);
        assert_eq!((s["state"].as_str(), s["reason"].as_str()), (Some("needs"), Some("question")));
        let s = written("needs", &ask("PermissionRequest"), &s);
        assert_eq!(s["reason"], "question");
        let note = json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt",
            "message": "Claude needs your permission" });
        let s = written("needs", &note, &s);
        assert_eq!(
            (s["reason"].as_str(), s["message"].as_str()),
            (Some("question"), Some("Claude is asking you a question"))
        );
        assert_eq!(
            after("working", &ask("PostToolUse"), &s),
            Some(("working".into(), None, String::new()))
        );

        // ExitPlanMode the same, its notification naming the plan.
        let plan = |event: &str| json!({ "hook_event_name": event, "tool_name": "ExitPlanMode" });
        let s = written("working", &plan("PreToolUse"), &Value::Null);
        let s = written("needs", &plan("PermissionRequest"), &s);
        let s = written("needs", &note, &s);
        assert_eq!(s["reason"], "question");

        // Codex's request_user_input fires PreToolUse with its own name, PostToolUse after the
        // last answer.
        let codex = json!({ "hook_event_name": "PreToolUse", "tool_name": "request_user_input" });
        assert_eq!(
            after("working", &codex, &Value::Null),
            Some(("needs".into(), Some("question"), "Codex is asking you a question".into()))
        );
    }

    /// A background subagent's tool calls come after its session's turn has ended (recorded
    /// from Claude Code 2.1.337). While the turn's end listed tasks still running, they leave the
    /// record as it is, its question too: they're that work, not a turn. Not "needs you", which
    /// a call most likely answers (one a background subagent makes while the prompt still waits
    /// doesn't, and reads as working, as before). With no task known they write working, as
    /// before; and the session's own calls, with no `agent_id`, as ever. (`still_asked` decides
    /// first, for a prompt that says what it asks.)
    #[test]
    fn a_background_subagents_tool_calls_leave_its_session_as_it_was() {
        let pre = recorded("claude-subagent-pre-tool.json");
        let mut post = pre.clone();
        post["hook_event_name"] = json!("PostToolUse");
        let mut asks = pre.clone();
        asks["tool_name"] = json!("AskUserQuestion");
        let done = json!({ "state": "done", "message": "Claude is waiting for your input" });
        let tasks = |mut prev: Value| {
            prev["background"] = json!(1);
            prev
        };
        let unchanged = |prev: &Value| {
            let mut v = json!({ "state": prev["state"], "message": prev["message"] });
            if !prev["reason"].is_null() {
                v["reason"] = prev["reason"].clone();
            }
            v
        };
        let needs = json!({ "state": "needs", "reason": "permission", "message": "Run the build" });
        for call in [&pre, &post, &asks] {
            for prev in [&done, &json!({ "state": "idle", "message": "" })] {
                assert_eq!(written("working", call, &tasks(prev.clone())), unchanged(prev));
            }
            let working = tasks(json!({ "state": "working", "message": "" }));
            assert_eq!(written("working", call, &working)["state"], "working");
        }
        // After "needs you" a call is the answer: the prompt doesn't come back once answered.
        assert_eq!(written("working", &pre, &tasks(needs.clone()))["state"], "working");
        assert_eq!(written("working", &post, &tasks(needs.clone()))["state"], "working");
        // No task known: as any call.
        for prev in [&done, &needs] {
            assert_eq!(written("working", &pre, prev)["state"], "working");
            assert_eq!(written("working", &post, prev)["state"], "working");
            assert_eq!(written("working", &asks, prev)["state"], "needs");
        }
        // The session's own calls have no `agent_id`: its question is "needs you" whatever runs.
        let own = |call: &Value| {
            let mut own = call.clone();
            own.as_object_mut().unwrap().remove("agent_id");
            own
        };
        assert_eq!(written("working", &own(&pre), &tasks(done.clone()))["state"], "working");
        assert_eq!(written("working", &own(&asks), &tasks(done.clone()))["state"], "needs");
        let mut odd = pre.clone();
        odd["agent_id"] = json!(7);
        assert_eq!(written("working", &odd, &tasks(done.clone()))["state"], "working");
    }

    /// The record after `v`, as Claude's hook for start 41-7 writes it over `prev`.
    fn next(state_arg: &str, v: &Value, prev: &Record) -> Record {
        next_record(state_arg, v, prev, Some(Cli::Claude), Some("ENG-52"), Some("41-7")).unwrap()
    }

    /// What Claude Code 2.1.358 ran while one of two subagents waited on a permission prompt and
    /// the other finished: none of it answers the prompt, so the record stays as it was, but for
    /// the tasks a turn's end lists.
    #[test]
    fn a_permission_prompt_outlasts_what_else_the_session_does() {
        let asked = recorded("claude-subagent-permission.json");
        let mut first = next("needs", &asked, &Record::default());
        first.ts = 7; // Asked a while ago.
        let id = asked["agent_id"].as_str().unwrap();
        assert_eq!((first.agent.as_deref(), first.permission()), (Some(id), true));

        let mut call = recorded("claude-subagent-pre-tool.json");
        call["agent_id"] = json!("a82dfc466");
        let mut ended = call.clone();
        ended["hook_event_name"] = json!("PostToolUse");
        // Another subagent asked to run the very same command.
        let mut same = ended.clone();
        same["tool_input"] = asked["tool_input"].clone();
        let task = json!({ "hook_event_name": "PostToolUse", "tool_name": "Agent",
            "tool_input": { "description": "Review", "prompt": "Review" } });
        let back = json!({ "hook_event_name": "UserPromptSubmit",
            "prompt": "<task-notification>\n<task-id>a82dfc466</task-id>" });
        let compacted = json!({ "hook_event_name": "SessionStart", "source": "compact" });
        for v in [&call, &ended, &same, &task, &compacted] {
            assert_eq!(next("working", v, &first), first, "{v}");
        }
        // A turn begins beside it.
        let begun = Record { beside: Some(HookState::Working), ..first.clone() };
        assert_eq!(next("working", &back, &first), begun);
        // The turn ends with the subagent that asked still running.
        let stop = |tasks: &[&str]| {
            let tasks: Vec<Value> = tasks.iter().map(|id| json!({ "id": id })).collect();
            json!({ "hook_event_name": "Stop", "background_tasks": tasks })
        };
        let over = next("done", &stop(&[id, "b1"]), &first);
        assert_eq!(
            over,
            Record { background: Some(2), beside: Some(HookState::Done), ..first.clone() }
        );
        assert_eq!(next("working", &back, &over).beside, Some(HookState::Working));
        // Without it, nothing is left to answer.
        assert_eq!(next("done", &stop(&["b1"]), &first).state, HookState::Done);
        assert_eq!(next("done", &stop(&[]), &first).state, HookState::Done);
    }

    /// Claude's reminder, once something wrote over the prompt's own record, says only that one
    /// waits: subagents' calls leave it, and the session's own next call or turn ends it.
    #[test]
    fn a_reminder_of_a_prompt_outlasts_subagents_calls() {
        let reminder = json!({ "hook_event_name": "Notification",
            "notification_type": "permission_prompt", "message": "Claude needs your permission" });
        let first = next("needs", &reminder, &Record::default());
        assert_eq!((first.permission(), &first.tool, &first.agent), (true, &None, &None));
        for event in ["PreToolUse", "PostToolUse"] {
            let mut call = recorded("claude-subagent-pre-tool.json");
            call["hook_event_name"] = json!(event);
            assert_eq!(next("working", &call, &first), first, "{event}");
            call.as_object_mut().unwrap().remove("agent_id");
            assert_eq!(next("working", &call, &first).state, HookState::Working, "{event}");
        }
        let prompt = json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Go on" });
        assert_eq!(next("working", &prompt, &first).state, HookState::Working);
        let stop = json!({ "hook_event_name": "Stop" });
        assert_eq!(next("done", &stop, &first).state, HookState::Done);
    }

    /// A subagent's prompt and the end of the turn that started it run their hooks at once: the
    /// one that waited sees what the other wrote. One that waits too long writes all the same.
    #[test]
    fn hooks_that_run_at_once_take_turns() {
        let dir = crate::store::state_dir().join("hooks-at-once");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ENG-52.json");
        let asked = next("needs", &recorded("claude-subagent-permission.json"), &Record::default());
        let id = asked.agent.clone().unwrap();
        let stop = json!({ "hook_event_name": "Stop", "background_tasks": [{ "id": id }] });
        let ends = |tries| {
            in_turn(&path, tries, |prev| {
                let over = next("done", &stop, prev);
                status_file::write(&path, &over).unwrap();
                over
            })
        };
        let other = crate::events_log::turn_to_write(&dir, 1).unwrap();
        std::thread::scope(|s| {
            let end = s.spawn(|| ends(u32::MAX));
            std::thread::sleep(Duration::from_millis(100));
            status_file::write(&path, &asked).unwrap();
            drop(other);
            assert_eq!(end.join().unwrap().state, HookState::Needs);
        });
        std::fs::remove_file(&path).unwrap();
        let _other = crate::events_log::turn_to_write(&dir, 1).unwrap();
        assert_eq!(ends(2).state, HookState::Done);
        assert_eq!(status_file::read(&path).unwrap().state, HookState::Done);
    }

    #[test]
    fn a_permission_prompt_is_over_once_its_asker_goes_on() {
        let asked = recorded("claude-subagent-permission.json");
        let first = next("needs", &asked, &Record::default());
        let own = |event: &str, tool: &str| {
            let mut v = asked.clone();
            (v["hook_event_name"], v["tool_name"]) = (json!(event), json!(tool));
            v
        };
        // Approved, the tool ended; declined, the subagent called another.
        assert_eq!(next("working", &own("PostToolUse", "Bash"), &first).state, HookState::Working);
        assert_eq!(next("working", &own("PreToolUse", "Read"), &first).state, HookState::Working);
        // Declined, it ended: its call returned, or its result starts a turn. The call that left
        // it running in the background returned with it still asking.
        let id = asked["agent_id"].as_str().unwrap();
        let task = |response: Value| {
            json!({ "hook_event_name": "PostToolUse", "tool_name": "Agent",
                "tool_input": { "prompt": "Review" }, "tool_response": response })
        };
        let over = task(json!({ "status": "completed", "agentId": id }));
        assert_eq!(next("working", &over, &first).state, HookState::Working);
        let left = task(json!({ "isAsync": true, "status": "async_launched", "agentId": id }));
        assert_eq!(next("working", &left, &first), first);
        let back = json!({ "hook_event_name": "UserPromptSubmit",
            "prompt": format!("<task-notification>\n<task-id>{id}</task-id>") });
        assert_eq!(next("working", &back, &first).state, HookState::Working);
        let prompt = json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Go on" });
        assert_eq!(next("working", &prompt, &first).state, HookState::Working);
        let interrupt = json!({ "hook_event_name": "Interrupt" });
        assert_eq!(next("done", &interrupt, &first).state, HookState::Done);

        // The session's own prompt, beside another of its tools run at the same time.
        let mut asked = asked.clone();
        asked.as_object_mut().unwrap().remove("agent_id");
        let first = next("needs", &asked, &Record::default());
        let post = |command: &str| {
            json!({ "hook_event_name": "PostToolUse", "tool_name": "Bash",
                "tool_input": { "command": command } })
        };
        assert_eq!(next("working", &post("cargo test"), &first), first);
        assert_eq!(next("working", &post("touch report.txt"), &first).state, HookState::Working);
        let stop = recorded("claude-stop-background.json");
        assert_eq!(next("done", &stop, &first).state, HookState::Done);
        // Another start's prompt went with it, and Codex's is written over, as before.
        let late = Record { launch: Some("40-1".into()), ..first.clone() };
        assert_eq!(next("working", &post("cargo test"), &late).state, HookState::Working);
        let codex = next_record(
            "working",
            &post("cargo test"),
            &first,
            Some(Cli::Codex),
            None,
            Some("41-7"),
        );
        assert_eq!(codex.unwrap().state, HookState::Working);
    }

    #[test]
    fn permission_prompts_carry_the_command() {
        let prev = Record::default();
        let asked = |input: Value| {
            let v = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash",
                "tool_input": input });
            entry_for(HookState::Working, &v, &prev).unwrap()
        };
        let e = asked(json!({ "command": "rm   -rf\n target", "description": "Clean" }));
        assert_eq!((e.tool.as_deref(), e.input.as_deref()), (Some("Bash"), Some("rm -rf target")));
        // Codex gives the command as words.
        let e = asked(json!({ "command": ["git", "push"] }));
        assert_eq!(e.input.as_deref(), Some("git push"));
        let e = asked(json!({ "file_path": "/etc/hosts" }));
        assert_eq!(e.input.as_deref(), Some("/etc/hosts"));
        let e = asked(json!({ "odd": 1 }));
        assert_eq!(e.input.as_deref(), Some(r#"{"odd":1}"#));
        assert_eq!(asked(Value::Null).input, None);
        let long = asked(json!({ "command": "x".repeat(2 * INPUT_KEPT) }));
        assert_eq!(long.input.unwrap().chars().count(), INPUT_KEPT);
        // The reminder notification keeps what the prompt said.
        let prev = Record {
            state: HookState::Needs,
            reason: Some(Reason::Permission),
            tool: Some("Bash".into()),
            input: Some("make".into()),
            ..Record::default()
        };
        let note = json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt",
            "message": "Claude needs your permission" });
        let e = entry_for(HookState::Needs, &note, &prev).unwrap();
        assert_eq!(e.input.as_deref(), Some("make"));
    }

    #[test]
    fn permission_prompts_say_so() {
        let bash = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash",
            "tool_input": { "command": "./build.sh", "description": "Run the build" } });
        let s = written("needs", &bash, &json!({ "state": "working" }));
        assert_eq!(
            (s["reason"].as_str(), s["message"].as_str()),
            (Some("permission"), Some("Run the build"))
        );
        // The notification that follows a prompt still showing after 6 s keeps it.
        let note = json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt",
            "message": "Claude needs your permission" });
        let again = written("needs", &note, &s);
        assert_eq!(
            (again["reason"].as_str(), again["message"].as_str()),
            (Some("permission"), Some("Run the build"))
        );
        // A Claude without PermissionRequest: the notification alone.
        assert_eq!(
            after("needs", &note, &json!({ "state": "working" })),
            Some(("needs".into(), Some("permission"), "Claude needs your permission".into()))
        );
        // Codex's approval, and one without a description.
        let codex = json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": { "command": "make" } });
        assert_eq!(
            after("needs", &codex, &Value::Null).unwrap().2,
            "Waiting for your approval to use Bash"
        );
        // A prompt of a kind taskman doesn't know waits until a hook says otherwise.
        let other = json!({ "hook_event_name": "Notification", "notification_type": "elicitation_dialog", "message": "Fill in" });
        assert_eq!(after("needs", &other, &Value::Null).unwrap().1, Some("question"));
    }

    #[test]
    fn notifications_that_are_not_prompts() {
        let idle = json!({ "hook_event_name": "Notification", "notification_type": "idle_prompt",
            "message": "Claude is waiting for your input" });
        assert_eq!(after("needs", &idle, &Value::Null).unwrap().0, "done");
        let auth =
            json!({ "hook_event_name": "Notification", "notification_type": "auth_success" });
        assert_eq!(after("needs", &auth, &Value::Null), None);
    }

    #[test]
    fn compacting_keeps_the_state() {
        let compact = json!({ "hook_event_name": "SessionStart", "source": "compact" });
        let working = json!({ "state": "working", "message": "" });
        assert_eq!(
            after("idle", &compact, &working),
            Some(("working".into(), None, String::new()))
        );
        let waiting =
            json!({ "state": "needs", "reason": "permission", "message": "Run the build" });
        assert_eq!(after("idle", &compact, &waiting).unwrap().1, Some("permission"));
        assert_eq!(after("idle", &compact, &Value::Null).unwrap().0, "idle");
        let startup = json!({ "hook_event_name": "SessionStart", "source": "startup" });
        assert_eq!(after("idle", &startup, &working).unwrap().0, "idle");
    }

    #[test]
    fn lets_sessions_run_taskman_status() {
        let v: Value = serde_json::from_str(&settings_json(
            Path::new("/usr/local/bin/taskman"),
            &Guarded::default(),
            &eng_52(Cli::Claude),
            &Line::with(Own::Leave),
        ))
        .unwrap();
        assert_eq!(
            v["permissions"]["allow"],
            json!([
                "Bash(taskman status:*)",
                "Bash(taskman events:*)",
                "Bash(taskman add:*)",
                "Bash(taskman project add:*)",
                "Bash(taskman move:*)",
                "Bash(taskman wake:*)",
                "Bash(taskman send:*)",
                "Bash(taskman read:*)",
                "Bash(taskman posts:*)"
            ])
        );
        assert_eq!(
            v["hooks"]["Stop"][0]["hooks"][0]["command"],
            format!("'/usr/local/bin/taskman' hook done{TOLD} --cli 'Claude'")
        );
        assert_eq!(
            v["hooks"]["PermissionRequest"][0]["hooks"][0]["command"],
            format!("'/usr/local/bin/taskman' hook needs{TOLD} --cli 'Claude'")
        );
    }

    /// The wake file's hook runs for that file alone, and has its exit wake the session.
    #[test]
    fn a_new_enough_claude_code_is_told_of_messages() {
        let settings = |version| {
            let session = Session { version, ..eng_52(Cli::Claude) };
            let (exe, line) = (Path::new("/opt/taskman"), Line::with(Own::Leave));
            let json = settings_json(exe, &Guarded::default(), &session, &line);
            serde_json::from_str::<Value>(&json).unwrap()["hooks"].clone()
        };
        let (old, new) = (settings(None), settings(Some("2.1.355")));
        let changed = &new["FileChanged"][0];
        let wake = "/state/taskman/status/acme-1f/ENG-52.wake";
        assert_eq!(changed["matcher"], format!("{wake}|ENG-52.wake"));
        let hook = &changed["hooks"][0];
        assert_eq!(hook["asyncRewake"], true);
        assert!(hook["command"].as_str().unwrap().starts_with("'/opt/taskman' hook wake --status"));
        for (event, word) in [("SessionStart", "idle"), ("CwdChanged", "watch")] {
            let command = new[event][0]["hooks"][0]["command"].as_str().unwrap();
            assert!(command.contains(&format!(" hook {word} --status ")), "{command}");
            assert!(command.ends_with(" --watch"), "{command}");
            let said = watch(event, Path::new("/state/taskman/status/acme-1f/ENG-52.json"));
            let said = &said.unwrap()["hookSpecificOutput"];
            assert_eq!(said["hookEventName"], event);
            assert_eq!(said["watchPaths"], json!([wake]));
        }
        assert_eq!(watch("Stop", Path::new("/state/ENG-52.json")), None);
        // The rest are as they were.
        for (event, was) in old.as_object().unwrap() {
            assert!(event == "SessionStart" || new[event] == *was, "{event}");
        }
        assert_eq!(old.as_object().unwrap().len() + 3, new.as_object().unwrap().len());
        assert!(!old.to_string().contains("--watch"));
    }

    /// What wakes a session comes as a prompt of its own, and is no message in its log.
    #[test]
    fn a_wake_up_is_not_logged_as_a_message() {
        let prompt = "<task-notification>\n<summary>Stop hook feedback\n</task-notification>\n\
                      <system-reminder>\nStop hook blocking error from command \"FileChanged\": \
                      taskman: message 7 from another agent is waiting";
        assert_eq!(events_log::received(prompt, false, 1), None);
    }

    #[test]
    fn denies_edits_to_taskmans_files_and_reads_of_its_tokens() {
        let guarded = Guarded {
            secret_files: vec![],
            folders: vec!["/home/tester/.local/state/taskman".into(), "/srv/cfg/tokens".into()],
            files: vec!["/srv/cfg/config.json".into()],
            secret: vec!["/srv/cfg/tokens".into()],
        };
        let v: Value = serde_json::from_str(&settings_json(
            Path::new("/usr/local/bin/taskman"),
            &guarded,
            &eng_52(Cli::Claude),
            &Line::with(Own::Leave),
        ))
        .unwrap();
        // `//` is the root; one `/` would be the settings' folder. Edit covers Write, and a
        // `Write(...)` rule would match nothing.
        assert_eq!(
            v["permissions"]["deny"],
            json!([
                "Edit(//home/tester/.local/state/taskman/**)",
                "Edit(//srv/cfg/tokens/**)",
                "Edit(//srv/cfg/config.json)",
                "Read(//srv/cfg/tokens/**)",
            ])
        );
        assert_eq!(v["permissions"]["allow"].as_array().unwrap().len(), 9);
    }

    #[test]
    fn rule_paths_are_literal() {
        let folder = |p: &str| pattern(Path::new(p), true);
        let file = |p: &str| pattern(Path::new(p), false);
        // Escaped for gitignore (`\[`), then that escaped again for Claude (`\\[`), which undoes
        // the second before gitignore reads it.
        assert_eq!(
            folder("/home/a[1]/st*te?/x\\y").unwrap(),
            r"//home/a\\[1\\]/st\\*te\\?/x\\\\y/**"
        );
        assert_eq!(folder("/home/tester/state/").unwrap(), "//home/tester/state/**");
        assert_eq!(
            file("/home/tester/My Config (2)/c.json").unwrap(),
            r"//home/tester/My Config \(2\)/c.json"
        );
        assert_eq!(file("/home/tester/c.json  ").unwrap(), r"//home/tester/c.json\\ \\ ");
        // Never a rule that means something else: relative to the settings' folder or the
        // session's, or the root's every file.
        assert_eq!(folder("state/taskman"), None);
        assert_eq!(folder("/"), None);
        use std::os::unix::ffi::OsStrExt;
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/home/\xff/state"));
        assert_eq!(pattern(odd, true), None);
        // A line break would leave a second pattern, matching `state/taskman` at any depth.
        for odd in ["/home/tester\nstate/taskman", "/home/tester\r/state", "/home/a\u{1b}b"] {
            assert_eq!(pattern(Path::new(odd), true), None, "{odd:?}");
            assert_eq!(pattern(Path::new(odd), false), None, "{odd:?}");
        }
    }

    #[test]
    fn guards_a_path_through_a_link_in_both_forms() {
        let dir = crate::store::state_dir().join("forms");
        std::fs::create_dir_all(dir.join("real")).unwrap();
        let link = dir.join("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(dir.join("real"), &link).unwrap();
        let real = std::fs::canonicalize(dir.join("real")).unwrap();
        assert_eq!(forms(&link), [link.clone(), real.clone()]);
        // A config file not made yet resolves through its folder.
        assert_eq!(
            forms(&link.join("config.json")),
            [link.join("config.json"), real.join("config.json")]
        );
        assert_eq!(forms(&real), std::slice::from_ref(&real));
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(forms(Path::new("no-such-config.json"))[0], cwd.join("no-such-config.json"));
    }

    #[test]
    fn guards_the_state_and_config_taskman_uses() {
        let g = Guarded::current();
        assert!(g.folders.contains(&crate::store::state_dir()), "{g:?}");
        assert!(g.secret.contains(&crate::token_file::dir()), "{g:?}");
    }

    #[test]
    fn guards_what_the_remote_client_keeps() {
        let config = crate::store::config_path().parent().unwrap().to_path_buf();
        let remote = config.join("remote");
        // In taskman's own config folder, the whole folder.
        let kept = crate::remote::kept;
        let g = Guarded::of(Some(config), kept(), || unreachable!());
        assert!(g.secret.contains(&remote) && g.secret_files.is_empty(), "{g:?}");
        // Beside a file `TASKMAN_CONFIG` names, the client's files only.
        let g = Guarded::of(None, kept(), || false);
        assert!(!g.secret.contains(&remote) && !g.folders.contains(&remote), "{g:?}");
        let rules = g.deny_rules();
        for name in ["login.json", "remote", "id_ed25519", "ssh_config"] {
            let file = pattern(&remote.join(name), false).unwrap();
            for tool in ["Edit", "Read"] {
                assert!(rules.contains(&format!("{tool}({file})")), "{tool} {name}: {rules:?}");
            }
        }
        // What an interrupted save left.
        let left = format!("Read(/{}/.remote.*tmp)", remote.display());
        assert!(rules.contains(&left), "{left}: {rules:?}");
        // Not in someone else's folder: a file by such a name is theirs.
        let g = Guarded::of(None, kept(), || true);
        assert!(g.secret_files.is_empty() && g.files.len() == 1, "{g:?}");
    }

    #[test]
    fn guards_the_remote_clients_files_at_a_linked_folders_real_path_before_login_makes_it() {
        let root = crate::store::scratch::dir();
        std::fs::create_dir_all(root.join("real")).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let kept = (root.join("link/remote"), vec!["remote", "id_ed25519"]);
        let g = Guarded::of(None, kept, || false);
        for file in ["remote", "id_ed25519"] {
            for folder in ["link/remote", "real/remote"] {
                let file = root.join(folder).join(file);
                assert!(g.secret_files.contains(&file), "{}: {g:?}", file.display());
            }
        }
    }

    /// What Claude makes of a rule's content before matching (Claude Code 2.1.330): `\\`, `\(`
    /// and `\)` undone, any other `\` left for gitignore. None for a bare parenthesis, which
    /// `pattern` never leaves, as a parser looking for the rule's end could stop there.
    fn claude_unescape(content: &str) -> Option<String> {
        let mut out = String::new();
        let mut chars = content.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if matches!(chars.peek(), Some('\\' | '(' | ')')) => out.push(chars.next()?),
                '(' | ')' => return None,
                c => out.push(c),
            }
        }
        Some(out)
    }

    /// The path a gitignore pattern names literally, or None where a pattern character is left
    /// unescaped, a `\` escapes nothing, a line break splits it, or it ends in an unescaped
    /// space, which gitignore drops.
    fn gitignore_literal(pattern: &str) -> Option<String> {
        let mut out = String::new();
        let mut chars = pattern.chars();
        let mut escaped = false;
        while let Some(c) = chars.next() {
            escaped = c == '\\';
            match c {
                '\\' => out.push(chars.next()?),
                '*' | '?' | '[' | ']' | '\n' | '\r' => return None,
                c => out.push(c),
            }
        }
        (escaped || !out.ends_with(' ')).then_some(out)
    }

    /// The path a rule's content names, as Claude then gitignore read it.
    fn named(content: &str) -> Option<String> {
        gitignore_literal(&claude_unescape(content)?)
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        #[test]
        fn a_rule_names_exactly_its_path(
            parts in proptest::collection::vec(r"[a-z\\()\[\]*? ]{1,8}|[^/\x00]{1,12}", 1..5),
        ) {
            let path = format!("/{}", parts.join("/"));
            if path.chars().any(char::is_control) {
                proptest::prop_assert_eq!(pattern(Path::new(&path), false), None);
                proptest::prop_assert_eq!(pattern(Path::new(&path), true), None);
                return Ok(());
            }
            let p = pattern(Path::new(&path), false).unwrap();
            proptest::prop_assert!(p.starts_with("//"), "{p}");
            proptest::prop_assert_eq!(named(&p[1..]), Some(path.clone()));
            // A folder's `/**` follows the path, so a file in it stands for what it matches.
            let f = pattern(Path::new(&path), true).unwrap();
            let base = f.strip_suffix("/**").unwrap();
            proptest::prop_assert_eq!(named(&format!("{}/f", &base[1..])), Some(path + "/f"));
        }
    }

    #[test]
    fn quotes_the_binary_path_for_the_shell() {
        let v: Value = serde_json::from_str(&settings_json(
            Path::new("/home/o'neil/bin/taskman"),
            &Guarded::default(),
            &eng_52(Cli::Claude),
            &Line::with(Own::Quiet),
        ))
        .unwrap();
        assert_eq!(
            v["hooks"]["Stop"][0]["hooks"][0]["command"],
            format!(r"'/home/o'\''neil/bin/taskman' hook done{TOLD} --cli 'Claude'")
        );
        let line = v["statusLine"]["command"].as_str().unwrap();
        assert!(line.starts_with(r"'/home/o'\''neil/bin/taskman' statusline --status "), "{line}");
        assert!(
            codex_config(Path::new("/a b/taskman"), &eng_52(Cli::Codex))[0]
                .contains(r#"command="'/a b/taskman' hook idle --status '"#)
        );
    }

    #[test]
    fn every_hook_is_told_of_its_session_on_its_command_line() {
        let session = eng_52(Cli::Claude);
        assert_eq!(session.words(), format!("{TOLD} --cli 'Claude'"));
        let line = Line::with(Own::Leave);
        let json = settings_json(Path::new("/opt/taskman"), &Guarded::default(), &session, &line);
        let v: Value = serde_json::from_str(&json).unwrap();
        let hooks = [
            ("SessionStart", "idle"),
            ("UserPromptSubmit", "working"),
            ("PreToolUse", "working"),
            ("PostToolUse", "working"),
            ("Notification", "needs"),
            ("PermissionRequest", "needs"),
            ("Stop", "done"),
            ("SessionEnd", "ended"),
        ];
        assert_eq!(v["hooks"].as_object().unwrap().len(), hooks.len());
        for (event, state) in hooks {
            assert_eq!(
                v["hooks"][event][0]["hooks"][0]["command"],
                format!("'/opt/taskman' hook {state}{TOLD} --cli 'Claude'"),
                "{event}"
            );
        }
        // The variables that name the session to its commands are the settings' own too.
        assert_eq!(v["env"], json!({ "TASKMAN_TICKET": "ENG-52", "TASKMAN_REPO": "/src/acme" }));
        for hook in codex_config(Path::new("/opt/taskman"), &eng_52(Cli::Codex)) {
            assert!(hook.starts_with("hooks.state=") || hook.contains(" --cli 'Codex'"), "{hook}");
        }
    }

    /// The words a session's settings carry are what the hook reads back, through the shell a
    /// CLI runs a hook's command with: spaces and quotes included.
    #[test]
    fn what_a_hook_is_told_survives_the_shell() {
        let odd = Session {
            status: Path::new("/st ate/o'neil/ENG-52.json"),
            name: "acme lead/ENG-52",
            ..eng_52(Cli::Codex)
        };
        let print = format!("printf '%s\\0'{}", odd.words());
        let out = std::process::Command::new("sh").arg("-c").arg(print).output().unwrap();
        let args: Vec<String> = String::from_utf8(out.stdout)
            .unwrap()
            .split_terminator('\0')
            .map(String::from)
            .collect();
        assert_eq!(
            Told::parse(&args),
            Some(Told {
                status: "/st ate/o'neil/ENG-52.json".into(),
                cwd: Some("/src/acme-ENG-52".into()),
                repo: Some("/src/acme".into()),
                name: Some("acme lead/ENG-52".into()),
                launch: Some("41-7".into()),
                cli: Some("Codex".into()),
            })
        );
        // A path that isn't UTF-8 can't be written in the settings: such a session's hooks are
        // told nothing, and go by their environment.
        use std::os::unix::ffi::OsStrExt;
        let raw = std::ffi::OsStr::from_bytes(b"/state/\xff/ENG-52.json");
        assert_eq!(Session { status: Path::new(raw), ..odd }.words(), "");
    }

    #[test]
    fn a_hook_told_its_status_file_reads_nothing_from_its_environment() {
        let never = |name: &'static str| -> Option<OsString> {
            panic!("{name} was read from the environment")
        };
        let all = [
            "--status",
            "/state/ENG-52.json",
            "--cwd",
            "/src/acme-ENG-52",
            "--repo",
            "/src/acme",
            "--name",
            "ENG-52",
            "--launch",
            "41-7",
            "--cli",
            "Codex",
        ];
        let told = Told::read(&strings(&all), never).unwrap();
        assert_eq!(
            told,
            Told {
                status: "/state/ENG-52.json".into(),
                cwd: Some("/src/acme-ENG-52".into()),
                repo: Some("/src/acme".into()),
                name: Some("ENG-52".into()),
                launch: Some("41-7".into()),
                cli: Some("Codex".into()),
            }
        );
        // What the command line leaves out stays out: nothing fills it in.
        let told = Told::read(&strings(&["--status", "/state/ENG-52.json"]), never).unwrap();
        assert_eq!(told, Told { status: "/state/ENG-52.json".into(), ..Told::default() });
        // A later taskman's flags are skipped with their values, and a folder that isn't an
        // absolute path is left out.
        let later = strings(&["--later", "x", "--cwd", "acme", "--status", "/s.json", "--name"]);
        assert_eq!(
            Told::read(&later, never),
            Some(Told { status: "/s.json".into(), ..Told::default() })
        );
        // Naming no status file, the command line says nothing at all.
        assert_eq!(Told::parse(&strings(&["--cwd", "/src/acme", "--status", "s.json"])), None);
        assert_eq!(Told::parse(&[]), None);
    }

    /// An update puts the new binary under sessions the older taskman started, whose hooks'
    /// commands have no arguments: they still say it all in their environment.
    #[test]
    fn a_session_an_older_taskman_started_says_it_in_its_environment() {
        let env = |name: &'static str| -> Option<OsString> {
            let value = match name {
                "TASKMAN_STATUS_FILE" => "/state/ENG-52.json",
                "TASKMAN_CWD" => "/src/acme-ENG-52",
                "TASKMAN_REPO" => "/src/acme",
                "TASKMAN_SESSION_NAME" => "ENG-52",
                "TASKMAN_LAUNCH" => "41-7",
                "TASKMAN_CLI" => "Claude",
                _ => return None,
            };
            Some(value.into())
        };
        assert_eq!(
            Told::read(&[], env),
            Some(Told {
                status: "/state/ENG-52.json".into(),
                cwd: Some("/src/acme-ENG-52".into()),
                repo: Some("/src/acme".into()),
                name: Some("ENG-52".into()),
                launch: Some("41-7".into()),
                cli: Some("Claude".into()),
            })
        );
        // Outside a session of taskman's there's nothing to go by, and the hook does nothing.
        assert_eq!(Told::read(&[], |_| None), None);
    }

    /// A turn's git calls in a ticket's worktree are given the project's git folders, from its
    /// own records. The worktree's `.git` file, rewritten to name another repository, changes no
    /// answer.
    #[test]
    fn a_turns_git_calls_in_a_worktree_go_by_the_projects_records() {
        let dir = crate::store::scratch::dir().join("hook-worktree-pointer");
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(dir).unwrap();
        let (main, wt) = (dir.join("acme"), dir.join("acme-ENG-53"));
        std::fs::create_dir_all(&main).unwrap();
        git_in(&main, &["init", "-q", "-b", "main"]);
        git_in(&main, &["commit", "-q", "--allow-empty", "-m", "start"]);
        git_in(&main, &["worktree", "add", "-q", "-b", "eng-53", wt.to_str().unwrap()]);
        let from = git_in(&wt, &["rev-parse", "HEAD"]);
        std::fs::write(wt.join("a.rs"), "a").unwrap();
        git_in(&wt, &["add", "a.rs"]);
        git_in(&wt, &["commit", "-q", "-m", "work"]);
        let made = git_in(&wt, &["rev-parse", "HEAD"]);
        git::trap::point(&wt, &dir);
        let repo = Some(main.as_path());
        let until = Instant::now() + stop_deadline(None);
        assert_eq!(head(repo, &wt), Some(made.clone()));
        let turn = made_since(repo, &wt, &from, until).unwrap();
        assert_eq!(turn, Made { commits: vec![made.clone()], files: vec!["a.rs".into()] });
        assert!(git::trap::sprung(&dir).is_empty(), "{:?}", git::trap::sprung(&dir));
        // Taken for a project's own folder, as with no project named, the same folder answers
        // for the repository its `.git` file names.
        let other = head(None, &wt);
        assert!(other.is_some() && other != Some(made), "{other:?}");
    }

    #[test]
    fn the_status_line_leaves_the_users_own_as_it_is() {
        let line = |own: Own| {
            let json = settings_json(
                Path::new("/opt/taskman"),
                &Guarded::default(),
                &eng_52(Cli::Claude),
                &Line::with(own),
            );
            serde_json::from_str::<Value>(&json).unwrap()["statusLine"].clone()
        };
        // Every path the command decides by is on its command line, fixed at the session's start.
        let command = "'/opt/taskman' statusline --status '/state/taskman/status/acme-1f/ENG-52.json' \
                       --launch '41-7' --user '/home/tester/.claude/settings.json' \
                       --project '/src/acme'";
        // None of theirs: taskman's alone, on a timer, as a session's limits move while its
        // own turn waits on subagents and nothing else runs a status line then.
        assert_eq!(
            line(Own::Quiet),
            json!({ "type": "command", "command": command, "refreshInterval": 30 })
        );
        // Theirs runs each time: only the two keys that make it run, so Claude Code's merge
        // keeps their padding and their timer, or none.
        assert_eq!(
            line(Own::Run("~/bin/line.sh".into())),
            json!({ "type": "command", "command": command })
        );
        // Where Claude Code picks the line, the settings say nothing of one.
        assert_eq!(line(Own::Leave), Value::Null);
    }

    /// A rollout file of Codex's, in its sessions folder (the tests' own: `Cli::home`), holding
    /// `text`.
    fn rollout(name: &str, text: &str) -> PathBuf {
        let path = Cli::Codex.home().join("sessions/2026/10/09").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn codex_limits_are_saved_from_the_end_of_its_rollout_file() {
        let dir = crate::store::scratch::dir().join("hook-limits");
        std::fs::create_dir_all(&dir).unwrap();
        let status = dir.join("ENG-52.json");
        let week = std::fs::read_to_string("tests/fixtures/limits/codex-week.jsonl").unwrap();
        let path = rollout("rollout-2026-10-09T10-33-01-01a120c3.jsonl", &week);
        let at = |event: &str| json!({ "hook_event_name": event, "transcript_path": path });
        let saved = || limits::read(&limits::file(&status));
        // Only for a CLI that keeps its limits there, and only when the hook knows which it is.
        save_limits(&status, Some(Cli::Claude), &at("PostToolUse"));
        save_limits(&status, None, &at("PostToolUse"));
        assert_eq!(saved(), None);
        // Only at a hook that can follow a model response, or at the session's start.
        for event in ["UserPromptSubmit", "PreToolUse", "PermissionRequest", ""] {
            save_limits(&status, Some(Cli::Codex), &at(event));
            assert_eq!(saved(), None, "{event}");
        }
        save_limits(&status, Some(Cli::Codex), &at("Stop"));
        let reading = saved().unwrap();
        assert_eq!((reading.cli.as_str(), reading.windows[0].used), ("Codex", 5.0));
        for event in ["PostToolUse", "SessionStart"] {
            std::fs::remove_file(limits::file(&status)).unwrap();
            save_limits(&status, Some(Cli::Codex), &at(event));
            assert_eq!(saved(), Some(reading.clone()), "{event}");
        }
        // A file with no limits, a missing one and no path at all leave the reading as it was.
        std::fs::write(&path, "{}\n").unwrap();
        let gone =
            json!({ "hook_event_name": "Stop", "transcript_path": path.with_file_name("gone") });
        for input in [at("Stop"), gone, json!({ "hook_event_name": "Stop" })] {
            save_limits(&status, Some(Cli::Codex), &input);
            assert_eq!(saved(), Some(reading.clone()));
        }
    }

    #[test]
    fn codex_limits_are_read_only_from_its_own_folder_and_further_back_when_needed() {
        let dir = crate::store::scratch::dir().join("hook-limits-where");
        std::fs::create_dir_all(&dir).unwrap();
        let status = dir.join("ENG-61.json");
        let week = std::fs::read_to_string("tests/fixtures/limits/codex-week.jsonl").unwrap();
        let saved = || limits::read(&limits::file(&status));
        // The same file outside Codex's sessions folder is never read, with that folder there.
        rollout("rollout-other.jsonl", "");
        let outside = dir.join("rollout-elsewhere.jsonl");
        std::fs::write(&outside, &week).unwrap();
        let input = json!({ "hook_event_name": "Stop", "transcript_path": outside });
        save_limits(&status, Some(Cli::Codex), &input);
        assert_eq!(saved(), None);
        // A tool's long output after the last limits: they're found further back.
        let output = json!({ "timestamp": "2026-10-09T10:34:00.000Z", "type": "response_item",
            "payload": { "type": "function_call_output", "output": "x".repeat(200_000) } });
        let path = rollout("rollout-long.jsonl", &format!("{week}{output}\n"));
        let input = json!({ "hook_event_name": "Stop", "transcript_path": path });
        save_limits(&status, Some(Cli::Codex), &input);
        assert_eq!(saved().map(|r| r.windows[0].used), Some(5.0));
    }

    #[test]
    fn codex_trust_hash_matches_codex() {
        // Computed with Codex's formula, which reproduces the hashes Codex 0.161 stored on trust.
        assert_eq!(
            codex_hook_hash("stop", "'/usr/local/bin/taskman' hook done"),
            "sha256:2a1ea95d0889e9ae2c4b8a730a664ca38e62e54d157d2793d44062ff7e62d03d"
        );
    }

    #[test]
    fn codex_config_trusts_every_hook() {
        let args = codex_config(Path::new("/usr/local/bin/taskman"), &eng_52(Cli::Codex));
        assert_eq!(args.len(), CODEX_HOOKS.len() + 1);
        let command = format!("'/usr/local/bin/taskman' hook done{TOLD} --cli 'Codex'");
        assert_eq!(
            args[5],
            format!(r#"hooks.Stop=[{{hooks=[{{type="command",command="{command}",timeout=3}}]}}]"#)
        );
        let state = args.last().unwrap();
        assert!(state.starts_with("hooks.state={"));
        // The hash is of the command as the session has it, arguments included: computed with
        // Codex's formula outside this code, like `codex_trust_hash_matches_codex`'s.
        assert!(state.contains(
            r#""/<session-flags>/config.toml:stop:0:0"={trusted_hash="sha256:f9ac74b2a8280c9ec5780b6ce036d23d146c7b96ad91a4caac56cc0ca3aec805"}"#
        ));
        assert_eq!(state.matches("trusted_hash").count(), CODEX_HOOKS.len());
    }

    /// With the limits a release keeps to: a git call is over within the time it has, the grace a
    /// hung git gets when it's stopped included; a turn's end with every git hung, even ones that
    /// ignore the request to end, is over by its CLI's deadline, however long the hook took to
    /// start, which leaves at least half of what that CLI gives a hook; a slow git still answering
    /// gets all of the wait while there's room; and a prompt's start runs its one call, over
    /// within its time.
    #[test]
    fn a_git_calls_limit_leaves_time_to_stop_it() {
        let grace = crate::proc::STOP_GRACE;
        let wait = RELEASE_GIT_WAIT;
        let (claude, codex) = (Some("Claude"), Some("Codex"));
        let ms = Duration::from_millis;
        // Writing the line, ending the hook and a busy machine need some of what the CLI gives
        // the hook after the deadline.
        for (cli, limit) in [(claude, CLAUDE_HOOK_TIMEOUT), (codex, CODEX_HOOK_TIMEOUT)] {
            let deadline = release_stop_deadline(cli);
            assert!(deadline * 2 <= Duration::from_secs(limit), "{cli:?}: {deadline:?}");
        }
        // Each CLI's own, by its label.
        assert_eq!(release_stop_deadline(claude), Cli::Claude.stop_git_deadline());
        assert_eq!(release_stop_deadline(codex), Cli::Codex.stop_git_deadline());
        // A session that doesn't say which CLI it runs gets the shortest, and so does one whose
        // label this taskman doesn't know, which `Cli::from_label` would take for Claude.
        assert_eq!(release_stop_deadline(None), release_stop_deadline(codex));
        assert_eq!(release_stop_deadline(Some("Gemini")), release_stop_deadline(codex));
        assert_eq!(Cli::from_label("Gemini"), Cli::Claude);
        // The limits a turn's end of `cli` gives its first three calls (`log_turn`) when the hook
        // took `start` to get to them and each git hangs and takes `cost(limit)` before it's over;
        // one left too little isn't run.
        let calls = |cli, start: Duration, cost: &dyn Fn(Duration) -> Duration| {
            let mut left = release_stop_deadline(cli).saturating_sub(start);
            let mut limits = Vec::new();
            for call in 0..3 {
                let limit = git_limit(left, wait);
                if limit.is_zero() {
                    break;
                }
                assert!(limit + grace <= left, "call {call}: {limit:?} with {left:?} left");
                left = left.saturating_sub(cost(limit));
                limits.push(limit);
            }
            limits
        };
        let ignoring = |limit: Duration| limit + grace;
        let ending = |limit: Duration| limit;
        // Every git ignoring the request to end, in a Codex session: the first call with the
        // whole wait, the second with what's left after its grace, and none for the third.
        assert_eq!(calls(codex, Duration::ZERO, &ignoring), [wait, ms(200)]);
        // Every git ending when asked: the second gets more, and the third still none.
        assert_eq!(calls(codex, Duration::ZERO, &ending), [wait, ms(450)]);
        // A Claude session has more than the 2.3 s it had before the deadline counted from the
        // hook's start: two calls with the whole wait, and the third runs too.
        assert_eq!(calls(claude, Duration::ZERO, &ignoring), [wait, wait, ms(150)]);
        assert_eq!(calls(claude, Duration::ZERO, &ending), [wait, wait, ms(650)]);
        // A hook slow to start has less for git, never more time in all: 0.7 s to start leaves
        // one call, and 1.3 s none.
        assert_eq!(calls(codex, ms(700), &ignoring), [ms(550)]);
        assert!(calls(codex, ms(1300), &ignoring).is_empty());
        let total = release_stop_deadline(codex);
        // The first call gets all of the wait, as a slow git should.
        assert_eq!(git_limit(total, wait), wait);
        // A prompt's start: one call, run and over within `wait` itself.
        let prompt = git_limit(wait, wait);
        assert!(!prompt.is_zero() && prompt + grace <= wait, "{prompt:?}");
        // However much is left, a call and its stopping fit in it, and one that would get less
        // than the floor isn't started.
        for left in (0..3000).map(Duration::from_millis) {
            let limit = git_limit(left, wait);
            assert!(limit <= wait);
            assert!(limit.is_zero() || (limit >= GIT_FLOOR && limit + grace <= left), "{left:?}");
        }
        assert_eq!(git_limit(grace + GIT_FLOOR / 2, wait), Duration::ZERO);
    }
}
