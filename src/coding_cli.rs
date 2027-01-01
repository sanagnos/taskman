//! Each difference between the coding CLIs a session can run (`store::Cli`) as a method on `Cli`, as
//! `tracker.rs` has them for trackers: how it starts, where it keeps its transcripts, which keys
//! answer its prompts, and what its sessions can do.

use crate::events;
use crate::hook;
use crate::limits;
use crate::statusline;
use crate::store::{self, Cli};
use crate::util;
use crossterm::event::KeyCode;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A fork's first launch (`Cli::fork_args`): the conversation it copies, and what it starts with.
pub struct ForkStart<'a> {
    /// The source's conversation id.
    pub source: &'a str,
    /// The fork's own id, for a CLI that takes one up front (`Cli::chooses_fork_id`).
    pub id: Option<&'a str>,
    /// Its first message, which tells it who it is now.
    pub message: &'a str,
    pub cwd: &'a Path,
    /// Record no system prompt, so the fork's own brief replaces the one the source recorded
    /// (`Ticket::prompt_snapshot_off`).
    pub snapshot_off: bool,
}

/// What the installed CLI says about forking (`Cli::probe_fork`).
#[derive(Clone, Debug, PartialEq)]
pub struct ForkProbe {
    /// None when it didn't answer in time.
    pub version: Option<String>,
    /// Whether it can be told not to record the system prompt (`ForkStart::snapshot_off`).
    pub snapshot_off: bool,
}

/// How many of the screen's last rows with text can hold the footer of Codex's question
/// (`Cli::asks_approval`): its longest wraps to this many in a pane of 20 columns.
const FOOTER_ROWS: usize = 4;

/// What the CLI prints for `cmd`; None when it doesn't answer in time.
fn said(cmd: &mut std::process::Command) -> Option<String> {
    let out = crate::proc::run(cmd, std::time::Duration::from_secs(5)).ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether version `v` is `min` or newer; false when it isn't a version.
fn at_least(v: &str, min: &str) -> bool {
    matches!((crate::update::parse(v), crate::update::parse(min)), (Some(v), Some(m)) if v >= m)
}

/// Whether `program` is a file that can be run: at its path, from `cwd`, or in a folder of `path`.
fn installed_in(program: &str, path: &std::ffi::OsStr, cwd: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let runs = |p: PathBuf| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.starts_with(['/', '.']) {
        return runs(cwd.join(program));
    }
    std::env::split_paths(path).any(|dir| runs(cwd.join(dir).join(program)))
}

impl Cli {
    pub const ALL: [Cli; 2] = [Cli::Claude, Cli::Codex];

    pub fn label(self) -> &'static str {
        match self {
            Cli::Claude => "Claude",
            Cli::Codex => "Codex",
        }
    }

    pub fn from_label(s: &str) -> Cli {
        Cli::named(s).unwrap_or_default()
    }

    /// The CLI labelled `s`, None for a label none has.
    pub fn named(s: &str) -> Option<Cli> {
        Cli::ALL.into_iter().find(|c| c.label() == s)
    }

    /// Whether it's the one a session runs unless told otherwise, which tickets.json leaves out
    /// and the pane's label doesn't name.
    pub fn is_default(&self) -> bool {
        *self == Cli::default()
    }

    /// What the user installs, as an error that it's missing names it.
    pub fn product(self) -> &'static str {
        match self {
            Cli::Claude => "Claude Code",
            Cli::Codex => "Codex",
        }
    }

    /// The variable that names another command to run for it.
    pub fn program_var(self) -> &'static str {
        match self {
            Cli::Claude => "TASKMAN_CLAUDE",
            Cli::Codex => "TASKMAN_CODEX",
        }
    }

    /// The command a session runs: `program_var`'s, else the CLI's own.
    pub fn program(self) -> String {
        let default = match self {
            Cli::Claude => "claude",
            Cli::Codex => "codex",
        };
        std::env::var(self.program_var()).unwrap_or_else(|_| default.into())
    }

    /// Whether the command a session runs is there to run: `program`, by path or on PATH, as
    /// portable_pty looks for it, a relative path from the folder a session starts in (here home,
    /// for the welcome screen).
    pub fn installed(self) -> bool {
        let path = std::env::var_os("PATH").unwrap_or_default();
        installed_in(&self.program(), &path, &crate::store::home())
    }

    /// Whether its sessions message each other, and other sessions can message them: Claude
    /// Code's ListAgents and SendMessage, by the name a session starts with.
    pub fn messages_agents(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// Whether its sessions are told that a message waits through a hook of taskman's (`ring`),
    /// which starts a turn or joins the one under way, rather than through a queue of the CLI's own
    /// (`queue_args`), which waits for the turn's end.
    pub fn told_by_hook(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// Why a session it starts at `version`, with its status file at `status`, couldn't be told of
    /// a message; None when it can. Claude Code's FileChanged hook came in 2.1.83, and an older
    /// one drops every hook of settings that name it, so a version that isn't known counts as one.
    pub fn cant_be_told(self, version: Option<&str>, status: &Path) -> Option<String> {
        const MIN: &str = "2.1.83";
        if !self.told_by_hook() {
            return None;
        }
        let name = self.product();
        let Some(v) = version else {
            return Some(format!(
                "{name} didn't say its version when the session started; restart the session to \
                 try again"
            ));
        };
        if !at_least(v, MIN) {
            return Some(format!(
                "that needs {name} {MIN} or newer, and it runs {}: update it, then restart the \
                 session",
                crate::untrusted::line(v)
            ));
        }
        crate::ring::matcher(status).is_none().then(|| {
            format!(
                "{name} can't watch a file in {}: its name has a character that means something \
                 else there",
                crate::untrusted::path(status.parent().unwrap_or(status))
            )
        })
    }

    /// Whether Claude Code at `version` has a hook for the user stopping a turn, which came in
    /// 2.1.335: an older one warns of a hook it doesn't know in a dialog as it starts.
    pub fn hooks_interrupts(version: Option<&str>) -> bool {
        version.is_some_and(|v| at_least(v, "2.1.335"))
    }

    /// How its sessions read message `id`, as the end of "read it with".
    pub fn reads_with(self, id: u64) -> String {
        match self {
            Cli::Claude => format!("`taskman read {id}`"),
            Cli::Codex => "the taskman read_message tool".into(),
        }
    }

    /// How its sessions send one to `to`, as the end of "send one with".
    pub fn sends_with(self, to: &str) -> String {
        match self {
            Cli::Claude => format!("`taskman send {to} \"...\"`"),
            Cli::Codex => "send_message".into(),
        }
    }

    /// The arguments that have it put `line` in the queue of conversation `thread`, to run as a
    /// turn once the one under way is over, or None when it has no such command. Codex's is its
    /// own (`codex queue`, stable since 0.179): it leaves what the user is typing alone, and a
    /// menu or a permission prompt on the screen. With no `-c`, which it refuses while its
    /// background server runs. If Codex gets a better way in, this is what it replaces.
    pub fn queue_args(self, thread: &str, line: &str) -> Option<Vec<String>> {
        match self {
            Cli::Claude => None,
            Cli::Codex => {
                Some(["queue", "--thread", thread, "--message", line].map(String::from).into())
            }
        }
    }

    /// Runs the CLI in `cwd` with `args` from `queue_args`, with the environment its sessions
    /// have as far as their conversations go; Err says why it didn't take the line. Waits for it,
    /// so not on the UI thread.
    pub fn queue(self, cwd: &Path, args: &[String], timeout: Duration) -> Result<(), String> {
        // Which the start would say in the words for a CLI that's missing.
        if !cwd.is_dir() {
            return Err(format!("its folder {} is gone", crate::untrusted::path(cwd)));
        }
        let mut cmd = std::process::Command::new(self.program());
        cmd.args(args).current_dir(cwd);
        for var in crate::app::NESTED_ENV {
            cmd.env_remove(var);
        }
        let name = self.product();
        let out = crate::proc::run(&mut cmd, timeout).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{name} isn't installed"),
            std::io::ErrorKind::TimedOut => format!("{name} didn't answer in time"),
            _ => format!("{name} couldn't be asked: {e}"),
        })?;
        if out.status.success() {
            return Ok(());
        }
        // Its last line says what went wrong, in words that can hold anything.
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.lines().rev().map(crate::untrusted::line).find(|l| !l.is_empty());
        let said = said.unwrap_or_else(|| "it didn't say why".into());
        Err(format!("{name} refused it: {}", crate::util::truncate(&said, 200)))
    }

    /// How long after its hook's process started a turn's end has its git calls over
    /// (`hook::log_turn`): well inside what the CLI gives a hook, as taskman sets it (Claude Code
    /// 5 s, Codex 3 s), since one it ends hasn't written the turn's line. What's left is for
    /// writing the line, ending the hook, a git stopped later than asked and a pause of the whole
    /// machine (see "`on origin` is what git recorded" in docs/design.md).
    pub fn stop_git_deadline(self) -> Duration {
        match self {
            Cli::Claude => Duration::from_millis(2500),
            Cli::Codex => Duration::from_millis(1500),
        }
    }

    /// Whether a command it runs in the background has no time limit and starts a turn in the
    /// session when it exits, also an idle one, for `taskman events --wait`.
    pub fn wakes_on_exit(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// Whether it runs commands in a sandbox that blocks network access and writes outside the
    /// session's folder, so a brief says which `taskman` commands to ask to run outside it.
    pub fn sandboxed(self) -> bool {
        match self {
            Cli::Claude => false,
            Cli::Codex => true,
        }
    }

    /// Whether a conversation can be running as one of its background sessions (`claude --bg`),
    /// so a resume refuses and names the job (`background`).
    pub fn runs_in_background(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// Whether it has the race that switches a running session onto the conversation of another
    /// started in the same folder (see `session_ids`), so a conflict is its bug to report.
    pub fn switches_conversations(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// Whether `code`, unmodified, answers the permission prompt it shows (Enter and the
    /// interrupts do for every CLI).
    pub fn answers_prompt(self, code: KeyCode) -> bool {
        match self {
            // Claude's options are numbered and a digit picks one at once.
            Cli::Claude => matches!(code, KeyCode::Char('1'..='9')),
            // Codex's yes and no. Its other shortcuts (p, a) and digits are on some prompts
            // only, and one that isn't an option does nothing; Codex redraws its prompt every
            // second, so the quiet check couldn't undo the switch. Those answers show when the
            // next hook fires.
            Cli::Codex => matches!(code, KeyCode::Char('y' | 'n')),
        }
    }

    /// Whether `code` opens a field for adding to the prompt's answer, where digits and letters
    /// are text: Claude's Tab.
    pub fn amends_prompt(self, code: KeyCode) -> bool {
        match self {
            Cli::Claude => code == KeyCode::Tab,
            Cli::Codex => false,
        }
    }

    /// Whether something other than the user may answer the approval request a PermissionRequest
    /// hook reports: Codex's automatic reviewer (`approvals_reviewer = "auto_review"`, or
    /// "Approve for me" in `/permissions`) gets each request after the hook has run. Claude has
    /// no reviewer.
    pub fn reviews_approvals(self) -> bool {
        match self {
            Cli::Claude => false,
            Cli::Codex => true,
        }
    }

    /// Whether the CLI asks the user about an approval request its PermissionRequest hook reported
    /// (`Status::review`), on its `screen` or in its terminal `title`. Every question Codex can
    /// put to the user after that hook (design.md's "Codex's reviewer deciding an approval" lists
    /// them) is told by:
    /// - the title, "[ ! ] Action Required" (the mark blinks), unless `tui.terminal_title` leaves
    ///   its activity out;
    /// - its footer, at the bottom of the screen, where a narrow window wraps it;
    /// - a line saying another of its threads waits, which Codex shows instead of the question.
    pub fn asks_approval(self, screen: &str, title: &str) -> bool {
        match self {
            Cli::Claude => false,
            Cli::Codex => {
                let lines = || screen.lines().map(str::trim).filter(|l| !l.is_empty());
                // Only the bottom: a command's output or a file can hold the same words.
                let mut footer: Vec<&str> = lines().rev().take(FOOTER_ROWS).collect();
                footer.reverse();
                let footer = footer.join(" ");
                let thread_waits = |l: &str| {
                    l.starts_with("! Approval needed in ")
                        || (l.starts_with("Side from ")
                            && (l.contains(" needs approval") || l.contains(" needs input")))
                };
                title.contains("] Action Required")
                    || (footer.contains(" to cancel")
                        && (footer.contains(" to confirm or ") || footer.contains(" to submit")))
                    || footer.contains(" to submit answer")
                    || footer.contains(" to submit all")
                    || lines().any(thread_waits)
            }
        }
    }

    /// Whether `screen` shows the CLI asking whether to trust the session's folder, which it asks
    /// in a folder it hasn't been told to trust, before any hook runs (`Status::trust`). Its
    /// options tell it: Claude's "Yes, I trust this folder" (earlier versions asked "Do you
    /// trust the files in this folder?"), Codex's "Trust and continue".
    pub fn asks_trust(self, screen: &str) -> bool {
        let asks = |needles: &[&str]| screen.lines().any(|l| needles.iter().any(|n| l.contains(n)));
        match self {
            Cli::Claude => {
                asks(&["Yes, I trust this folder", "Do you trust the files in this folder?"])
            }
            Cli::Codex => asks(&["1. Trust and continue"]),
        }
    }

    /// The key that shows the whole conversation, rows the pane's history has dropped included:
    /// Claude's transcript mode, Codex's transcript view. The default of each; both can rebind it.
    pub fn transcript_key(self) -> &'static str {
        match self {
            Cli::Claude => "ctrl+o",
            Cli::Codex => "ctrl+t",
        }
    }

    /// What `session` is started with to report its state through `taskman hook`, run as `exe`
    /// and told of the session on its command line: the `--settings` JSON for Claude, with the
    /// allow-list, the rules that keep its file tools off taskman's own files, and the status line
    /// that reads its usage limits and saves them beside the session's status file, unless the
    /// settings of its folder or of its project's main checkout have a say in which status line
    /// runs (`statusline::Line`); the `-c` overrides for Codex.
    pub fn hooks(self, exe: &Path, session: &hook::Session) -> Vec<String> {
        match self {
            Cli::Claude => {
                let line = statusline::Line::at_start(
                    session.cwd,
                    session.repo,
                    session.status,
                    session.launch,
                );
                vec![hook::settings_json(exe, &hook::Guarded::current(), session, &line)]
            }
            Cli::Codex => {
                let mut config = hook::codex_config(exe, session);
                config.extend(crate::mcp::codex_config(exe, session));
                config
            }
        }
    }

    /// The account's usage limits as it last reported them in `text`: the input Claude Code
    /// gives a status line command, read at `now` as it carries no time, or the end of the
    /// rollout file Codex writes, whose lines have their own.
    pub fn limits(self, text: &str, now: i64) -> Option<limits::Reading> {
        match self {
            Cli::Claude => limits::parse_claude(text, now),
            Cli::Codex => limits::parse_codex(text),
        }
    }

    /// Whether it says what a session has cost, which taskman counts into the month's spend
    /// (`spend`): Claude Code's status line input has `cost.total_cost_usd`. Codex reports
    /// tokens, not a cost.
    pub fn reports_cost(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// The Settings row for the limit the user sets on its usage (`app::limit`).
    pub fn limit_label(self) -> &'static str {
        match self {
            Cli::Claude => "Claude limit",
            Cli::Codex => "Codex limit",
        }
    }

    /// The config file's key for the limit the user sets on its usage.
    pub fn limit_key(self) -> &'static str {
        match self {
            Cli::Claude => "claude_limit_percent",
            Cli::Codex => "codex_limit_percent",
        }
    }

    /// What `config` has under that key, as the file has it.
    fn limit_value(self, config: &store::Config) -> Option<&serde_json::Value> {
        match self {
            Cli::Claude => config.claude_limit_percent.as_ref(),
            Cli::Codex => config.codex_limit_percent.as_ref(),
        }
    }

    /// How many tasks the CLI says it still runs in the background as a turn ends, from the
    /// `input` of its Stop hook: subagents, shell commands and the like, started in the turn and
    /// not finished. Claude Code lists them there (`background_tasks`, as its hooks reference
    /// has it; seen in 2.1.336), one entry each until it ends, and each one's end starts a turn
    /// whose own end lists what's left. Every entry counts, as what its fields may hold isn't
    /// documented, but one whose `command` (seen in 2.1.355) is a wait for events and nothing
    /// else (`events::is_wait`), which is no work. None for a CLI that doesn't say: Codex.
    pub fn background_tasks(self, input: &serde_json::Value) -> Option<u32> {
        match self {
            Cli::Claude => {
                let tasks = input.get("background_tasks")?.as_array()?;
                let waits = |t: &&serde_json::Value| {
                    t.get("command").and_then(|c| c.as_str()).is_some_and(events::is_wait)
                };
                let work = tasks.iter().filter(|t| !waits(t)).count();
                Some(u32::try_from(work).unwrap_or(u32::MAX))
            }
            Cli::Codex => None,
        }
    }

    /// Whether the `input` of its Stop hook lists task `id` as running still. A subagent's is its
    /// `agent_id` (seen in Claude Code 2.1.358).
    pub fn still_runs(self, input: &serde_json::Value, id: &str) -> bool {
        match self {
            Cli::Claude => input["background_tasks"]
                .as_array()
                .is_some_and(|tasks| tasks.iter().any(|t| t["id"] == id)),
            Cli::Codex => false,
        }
    }

    /// Whether its hook's `input` says that subagent `id` has ended: the call that ran it returned,
    /// or its result starts a turn (both seen in Claude Code 2.1.358). A call that left it running
    /// in the background returns at once.
    pub fn subagent_over(self, input: &serde_json::Value, id: &str) -> bool {
        match self {
            Cli::Claude => {
                let ran = &input["tool_response"];
                let task = format!("<task-id>{id}</task-id>");
                ran["agentId"] == id && ran["isAsync"] != true
                    || input["prompt"].as_str().is_some_and(|p| p.contains(&task))
            }
            Cli::Codex => false,
        }
    }

    /// Whether its hooks tell what answers a permission prompt from the rest of what the session
    /// does while the prompt waits (`hook::still_asked`): seen in Claude Code 2.1.358. Codex's
    /// aren't known to run beside a prompt.
    pub fn tells_prompts_apart(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// Whether process `pid`, a shell it started, runs a wait for events and nothing else.
    pub fn runs_only_a_wait(self, pid: u32) -> bool {
        let Ok(pid) = i32::try_from(pid) else { return false };
        let crate::process::Read::Got(words) = crate::process::args(pid) else { return false };
        let command = words.last().map(|w| String::from_utf8_lossy(w));
        command.and_then(|c| self.shell_command(&c)).is_some_and(|c| events::is_wait(&c))
    }

    /// The command in `script`, what it gives `bash -c` to run one: Claude Code puts lines of its
    /// own around it, `... && eval 'COMMAND' < /dev/null && pwd -P >| FILE` (seen in 2.1.355). The
    /// first ` eval ` is its own: a later one is in the command, which can say anything. None
    /// when it isn't of that shape, and for Codex, which `events::is_wait` isn't asked about.
    fn shell_command(self, script: &str) -> Option<String> {
        match self {
            Cli::Claude => {
                let (_, word) = script.split_once(" eval ")?;
                Some(util::shell_word(word)?.0)
            }
            Cli::Codex => None,
        }
    }

    /// The percent of its week's limit the user limits it to in `config`, when one is set: a
    /// whole number from 1 to 100. Anything else set by hand is no limit (`limit_odd`).
    pub fn limit(self, config: &store::Config) -> Option<u8> {
        let percent = self.limit_value(config)?.as_u64()?;
        u8::try_from(percent).ok().filter(|percent| (1..=100).contains(percent))
    }

    /// Whether `config` has a limit for it that isn't one, which reads as no limit: taskman
    /// says so at start (`App::say_odd_limits`) rather than refuse a config file for it.
    pub fn limit_odd(self, config: &store::Config) -> bool {
        self.limit_value(config).is_some() && self.limit(config).is_none()
    }

    /// Sets that limit in `config`; None for no limit.
    pub fn set_limit(self, config: &mut store::Config, percent: Option<u8>) {
        let value = percent.map(serde_json::Value::from);
        match self {
            Cli::Claude => config.claude_limit_percent = value,
            Cli::Codex => config.codex_limit_percent = value,
        }
    }

    /// Whether what it reports of its limits carries no time of its own, so a reading is dated
    /// when taskman reads it: Claude Code's status line input. Codex's rollout lines each have
    /// theirs (`limits::confirmed`).
    pub fn limits_dated_when_read(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// The folder of the files whose end holds its limits, for a CLI whose hooks name such a
    /// file as the transcript, which `taskman hook` then reads them from: Codex's rollout files.
    /// Claude Code gives its limits to a status line command instead (`hooks`).
    pub fn limits_folder(self) -> Option<PathBuf> {
        match self {
            Cli::Claude => None,
            Cli::Codex => Some(self.home().join("sessions")),
        }
    }

    /// Arguments for a session named `name`, with `brief` as its instructions, resuming
    /// conversation `resume`, and `hooks` from `Cli::hooks`.
    pub fn args(
        self,
        name: &str,
        brief: &str,
        resume: Option<&str>,
        hooks: &[String],
    ) -> Vec<String> {
        let Some(sid) = resume else { return self.with(name, brief, hooks, vec![], vec![]) };
        match self {
            Cli::Claude => {
                self.with(name, brief, hooks, vec!["--resume".into(), sid.into()], vec![])
            }
            Cli::Codex => self.with(name, brief, hooks, vec![], vec!["resume".into(), sid.into()]),
        }
    }

    /// Arguments for a fork's first launch (`ForkStart`), otherwise as `args`.
    pub fn fork_args(
        self,
        name: &str,
        brief: &str,
        fork: &ForkStart,
        hooks: &[String],
    ) -> Vec<String> {
        match self {
            Cli::Claude => {
                let mut before: Vec<String> =
                    vec!["--resume".into(), fork.source.into(), "--fork-session".into()];
                if let Some(id) = fork.id {
                    before.extend(["--session-id".into(), id.into()]);
                }
                if fork.snapshot_off {
                    before.extend(self.no_prompt_snapshot());
                }
                self.with(name, brief, hooks, before, vec![fork.message.into()])
            }
            // Without -C, a fork in another folder than the source's stops at a question about
            // which folder to work in.
            Cli::Codex => {
                let after = vec![
                    "fork".into(),
                    fork.source.into(),
                    "-C".into(),
                    fork.cwd.to_string_lossy().into_owned(),
                    fork.message.into(),
                ];
                self.with(name, brief, hooks, vec![], after)
            }
        }
    }

    /// The arguments every launch has, between `before` and `after`.
    fn with(
        self,
        name: &str,
        brief: &str,
        hooks: &[String],
        before: Vec<String>,
        after: Vec<String>,
    ) -> Vec<String> {
        let mut args = before;
        match self {
            Cli::Claude => {
                for h in hooks {
                    args.extend(["--settings".into(), h.clone()]);
                }
                // The name is how other Claude sessions address this one (ListAgents /
                // SendMessage).
                args.extend([
                    "--name".into(),
                    name.into(),
                    "--append-system-prompt".into(),
                    brief.into(),
                ]);
            }
            Cli::Codex => {
                // -c also makes Codex run on its own rather than on its shared background
                // server, so a session never asks to restart that server, which other sessions
                // may be using.
                for h in hooks {
                    args.extend(["-c".into(), h.clone()]);
                }
                args.extend([
                    "-c".into(),
                    format!("developer_instructions={}", serde_json::Value::from(brief)),
                ]);
            }
        }
        args.extend(after);
        args
    }

    /// Whether a fork's id can be chosen up front (Claude's `--session-id`), so taskman knows it
    /// before the fork's hooks report it. Codex makes its own, which the hooks then report.
    pub fn chooses_fork_id(self) -> bool {
        match self {
            Cli::Claude => true,
            Cli::Codex => false,
        }
    }

    /// The oldest version that forks as `fork_args` asks: Claude Code's `--session-id` with
    /// `--fork-session`, Codex's `fork` command.
    pub fn min_fork_version(self) -> &'static str {
        match self {
            Cli::Claude => "2.0.73",
            Cli::Codex => "0.81.0",
        }
    }

    /// Why the CLI, at `version`, can't fork; None when it can, or its version isn't known.
    pub fn cant_fork(self, version: Option<&str>) -> Option<String> {
        let min = self.min_fork_version();
        let older = matches!(
            (version.and_then(crate::update::parse), crate::update::parse(min)),
            (Some(v), Some(m)) if v < m
        );
        older.then(|| {
            format!(
                "Forking needs {} {min} or newer, and this is {}: update it, then fork again",
                self.product(),
                version.unwrap_or_default()
            )
        })
    }

    /// The option that turns off recording the system prompt (Claude's
    /// `--system-prompt-snapshot`), which would keep a fork on the source's recorded prompt.
    fn snapshot_option(self) -> Option<&'static str> {
        match self {
            Cli::Claude => Some("--system-prompt-snapshot"),
            Cli::Codex => None,
        }
    }

    /// Arguments that turn off recording the system prompt (`snapshot_option`); none for a CLI
    /// that doesn't record it.
    pub fn no_prompt_snapshot(self) -> Vec<String> {
        self.snapshot_option().map_or_else(Vec::new, |o| vec![o.into(), "off".into()])
    }

    /// The installed version, from `--version`; None when it doesn't answer in time. Runs a
    /// command, so not on the UI thread.
    pub fn version(self) -> Option<String> {
        let mut cmd = std::process::Command::new(self.program());
        crate::util::parse_version(&said(cmd.arg("--version"))?)
    }

    /// `version` of the one a session started in `cwd` with `path` as its PATH would run: a
    /// version manager picks by folder, and a relative PATH entry or program is looked up from
    /// there.
    pub fn version_in(self, cwd: &Path, path: Option<&std::ffi::OsStr>) -> Option<String> {
        let mut cmd = std::process::Command::new(self.program());
        cmd.arg("--version").current_dir(cwd);
        if let Some(path) = path {
            cmd.env("PATH", path);
        }
        for var in crate::app::NESTED_ENV {
            cmd.env_remove(var);
        }
        crate::util::parse_version(&said(&mut cmd)?)
    }

    /// Whether the user wrote `prompt`, which UserPromptSubmit reports: Claude Code runs that hook
    /// for what it puts in itself too, another session's message or a background task's end
    /// (taskman's own wake-up is one). A prompt of the user's that starts as one of those counts
    /// as not theirs.
    pub fn typed_by_user(self, prompt: &str) -> bool {
        const PUT_IN: [&str; 5] = [
            "<task-notification>",
            "<cross-session-message",
            "<agent-message",
            "[Cross-session ",
            "Another Claude session sent a message",
        ];
        match self {
            Cli::Claude => !PUT_IN.iter().any(|p| prompt.trim_start().starts_with(p)),
            // It holds its queue after Esc, so any prompt that comes is the user's.
            Cli::Codex => true,
        }
    }

    /// What the installed CLI says about forking; Err when it doesn't say what a fork needs to
    /// know. Runs commands, so not on the UI thread.
    pub fn probe_fork(self) -> Result<ForkProbe, String> {
        let help = self
            .snapshot_option()
            .and_then(|_| said(std::process::Command::new(self.program()).arg("--help")));
        self.fork_probe(self.version(), help.as_deref())
    }

    /// What `probe_fork` makes of the CLI's `--version` and `--help`; `help` is None when it gave
    /// no answer, or wasn't asked (a CLI that doesn't record its system prompt).
    pub(crate) fn fork_probe(
        self,
        version: Option<String>,
        help: Option<&str>,
    ) -> Result<ForkProbe, String> {
        // Read from its help rather than guessed from a version: when the option came isn't known.
        let snapshot_off = match (self.snapshot_option(), help.filter(|h| !h.trim().is_empty())) {
            (None, _) => false,
            (Some(option), Some(help)) => help.contains(option),
            // A fork that went on recording would get the source's system prompt back when it
            // restarts.
            (Some(_), None) => {
                return Err(format!("{} didn't answer --help in time; try again", self.product()));
            }
        };
        Ok(ForkProbe { version, snapshot_off })
    }

    /// Where it keeps its transcripts. Unit tests get a folder in their state folder, so they can
    /// make transcripts and never read the user's, even with `CLAUDE_CONFIG_DIR` set.
    pub fn home(self) -> PathBuf {
        let (var, dir) = match self {
            Cli::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
            Cli::Codex => ("CODEX_HOME", ".codex"),
        };
        if cfg!(test) {
            return store::state_dir().join(dir);
        }
        std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| store::home().join(dir))
    }

    /// Whether it still has the transcript for conversation `sid`, so resuming will work.
    pub fn has_conversation(self, sid: &str) -> bool {
        self.transcript(sid).is_some()
    }

    /// Where it keeps the transcript for conversation `sid`, if it still has one. Codex's is the
    /// rollout file whose end holds its limits (`limits::last_in`).
    pub fn transcript(self, sid: &str) -> Option<PathBuf> {
        self.transcripts(&[sid]).pop().flatten()
    }

    /// The same for each of `sids`, in their order, in one look through its folder: Codex's has one
    /// for every day it was used.
    pub fn transcripts(self, sids: &[&str]) -> Vec<Option<PathBuf>> {
        let base = self.home();
        let mut found = vec![None; sids.len()];
        if sids.is_empty() {
            return found;
        }
        let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten();
        match self {
            Cli::Claude => {
                for dir in entries(&base.join("projects")).map(|d| d.path()) {
                    for (sid, at) in sids.iter().zip(&mut found).filter(|(_, at)| at.is_none()) {
                        *at = Some(dir.join(format!("{sid}.jsonl"))).filter(|p| p.exists());
                    }
                    if found.iter().all(Option::is_some) {
                        break;
                    }
                }
            }
            // Codex keeps sessions/YYYY/MM/DD/rollout-<timestamp>-<id>.jsonl.
            Cli::Codex => {
                let mut dirs = vec![base.join("sessions")];
                for _ in 0..3 {
                    dirs = dirs
                        .iter()
                        .flat_map(|d| entries(d))
                        .map(|e| e.path())
                        .filter(|p| p.is_dir())
                        .collect();
                }
                let suffixes: Vec<String> = sids.iter().map(|s| format!("-{s}.jsonl")).collect();
                for e in dirs.iter().flat_map(|d| entries(d)) {
                    let name = e.file_name();
                    let name = name.to_string_lossy();
                    if let Some(i) = suffixes.iter().position(|s| name.ends_with(s))
                        && found[i].is_none()
                    {
                        found[i] = Some(e.path());
                        if found.iter().all(Option::is_some) {
                            break;
                        }
                    }
                }
            }
        }
        found
    }

    /// Leaves a transcript for conversation `sid` where it keeps them (`home`), for a project at
    /// /src/acme, and says where.
    #[cfg(test)]
    pub fn leave_transcript(self, sid: &str) -> PathBuf {
        let path = match self {
            Cli::Claude => self.home().join(format!("projects/-src-acme/{sid}.jsonl")),
            Cli::Codex => self
                .home()
                .join(format!("sessions/2026/10/09/rollout-2026-10-09T10-00-00-{sid}.jsonl")),
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{}\n").unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn labels_round_trip_and_claude_is_the_default() {
        for cli in Cli::ALL {
            assert_eq!(Cli::from_label(cli.label()), cli);
        }
        assert_eq!(Cli::from_label("Gemini"), Cli::Claude);
        assert!(Cli::Claude.is_default() && !Cli::Codex.is_default());
        assert_eq!((Cli::Claude.product(), Cli::Codex.product()), ("Claude Code", "Codex"));
    }

    #[test]
    fn each_runs_its_own_program() {
        for (cli, var, default) in
            [(Cli::Claude, "TASKMAN_CLAUDE", "claude"), (Cli::Codex, "TASKMAN_CODEX", "codex")]
        {
            assert_eq!(cli.program_var(), var);
            assert_eq!(cli.program(), std::env::var(var).unwrap_or_else(|_| default.into()));
        }
    }

    #[test]
    fn only_claude_messages_runs_in_the_background_and_switches_conversations() {
        assert!(Cli::Claude.messages_agents() && !Cli::Codex.messages_agents());
        assert!(Cli::Claude.runs_in_background() && !Cli::Codex.runs_in_background());
        assert!(Cli::Claude.switches_conversations() && !Cli::Codex.switches_conversations());
    }

    #[test]
    fn what_claude_code_puts_in_is_not_the_users_prompt() {
        for prompt in [
            "<task-notification>\n<summary>Stop hook feedback",
            "<cross-session-message from=\"uds:/run/a.sock\" from-name=\"lead\">hi",
            "\n[Cross-session idle notice] lead is idle",
        ] {
            assert!(!Cli::Claude.typed_by_user(prompt), "{prompt}");
            assert!(Cli::Codex.typed_by_user(prompt), "{prompt}");
        }
        for prompt in ["go on", "", "what is a <task-notification>?"] {
            assert!(Cli::Claude.typed_by_user(prompt), "{prompt}");
        }
    }

    /// An older Claude Code, or one that didn't say, is never given a hook it doesn't know.
    #[test]
    fn a_claude_session_is_told_by_a_hook_its_version_has() {
        let status = Path::new("/state/ENG-52.json");
        let why = |v| Cli::Claude.cant_be_told(v, status);
        assert_eq!((why(Some("2.1.83")), why(Some("3.0.0"))), (None, None));
        assert!(why(Some("2.1.82")).unwrap().contains("2.1.83 or newer, and it runs 2.1.82"));
        assert!(why(None).unwrap().contains("didn't say its version"));
        assert!(why(Some("odd")).is_some());
        let odd = Cli::Claude.cant_be_told(Some("2.1.83"), Path::new("/a|b/ENG-52.json"));
        assert!(odd.unwrap().contains("can't watch"));
        assert_eq!(Cli::Codex.cant_be_told(None, status), None);
        for (v, has) in [(None, false), (Some("2.1.334"), false), (Some("2.1.335"), true)] {
            assert_eq!(Cli::hooks_interrupts(v), has, "{v:?}");
        }
        // One way to be told each.
        for cli in Cli::ALL {
            assert_ne!(cli.told_by_hook(), cli.queue_args("", "").is_some(), "{cli:?}");
        }
    }

    #[test]
    fn only_codex_is_sandboxed() {
        assert!(!Cli::Claude.sandboxed() && Cli::Codex.sandboxed());
    }

    #[test]
    fn each_answers_its_prompts_with_its_own_keys() {
        for c in '1'..='9' {
            assert!(Cli::Claude.answers_prompt(KeyCode::Char(c)), "{c}");
            assert!(!Cli::Codex.answers_prompt(KeyCode::Char(c)), "{c}");
        }
        for c in ['y', 'n'] {
            assert!(Cli::Codex.answers_prompt(KeyCode::Char(c)), "{c}");
            assert!(!Cli::Claude.answers_prompt(KeyCode::Char(c)), "{c}");
        }
        for cli in Cli::ALL {
            for code in [KeyCode::Char('0'), KeyCode::Char('p'), KeyCode::Up, KeyCode::Tab] {
                assert!(!cli.answers_prompt(code), "{cli:?} {code:?}");
            }
        }
        assert!(Cli::Claude.amends_prompt(KeyCode::Tab));
        assert!(!Cli::Claude.amends_prompt(KeyCode::Char('1')));
        assert!(!Cli::Codex.amends_prompt(KeyCode::Tab));
    }

    #[test]
    fn codex_shows_when_it_asks_for_an_approval() {
        let codex = |screen: &str| Cli::Codex.asks_approval(screen, "acme");
        // As Codex 0.180.0 draws each question, without its title.
        for screen in [
            // A command, an edit, network access or input for a running command.
            "  Would you like to run the following command?\n\n  $ cargo test\n\n› 1. Yes, proceed (y)\n  2. No, and tell Codex what to do differently (esc)\n\n  Press enter to confirm or esc to cancel\n\n\n",
            // With another key for cancelling.
            "› 1. Yes, proceed (y)\n\n  Press enter to confirm or q to cancel\n",
            // A subagent's, and as a narrow window wraps it.
            "  Thread: Robie [explorer]\n\n  $ echo hi\n\n  Press enter to confirm or esc to cancel or o to open thread\n",
            "  $ echo hi\n\n  Press enter to confirm or esc to\n  cancel\n",
            "  $ echo hi\n\n  Press enter to\n  confirm or esc to\n  cancel or o to\n  open thread\n",
            // An MCP server's tool, as a form: of one field, wrapped, and of several.
            "  Field 1/1\n  Allow this request?\n  › 1. Allow   Run the tool and continue\n    2. Cancel  Cancel this tool call\n\n\n  enter to submit | esc to cancel\n",
            "  Field 1/1\n  › 1. True\n\n  enter to submit | f6 to decline\n  esc to cancel\n",
            "  Field 2/2\n\n  enter to submit all | ←/→ to navigate fields | esc to cancel\n",
            // The same with `tool_call_mcp_elicitation` off, wrapped, and with notes open.
            "  Question 1/1 (1 unanswered)\n  › 1. Allow\n\n  tab to add notes | enter to submit answer | esc to interrupt\n",
            "  Question 1/1 (1 unanswered)\n\n  enter to submit answer\n  esc to interrupt\n",
            "  › Add notes\n\n  tab or esc to clear notes | enter to submit answer\n",
            // Another thread's, while this one is on screen.
            "  ! Approval needed in Robie [explorer]\n    /subagents to review requests\n\n› Ask Codex to do anything\n\n  GPT · /src/acme\n  ← for agents\n  ? for shortcuts\n  2 warnings\n",
            "› Ask Codex to do anything\n\n  Side from main thread · main needs approval · ⌃/ to switch\n",
            "› Ask Codex to do anything\n\n  Side from main thread · main needs input · ⌃/ to switch\n",
        ] {
            assert!(codex(screen), "{screen}");
            assert!(!Cli::Claude.asks_approval(screen, "[ ! ] Action Required"));
        }
        // Its title tells each of them too, where the window is too short for the footer.
        for title in ["[ ! ] Action Required | acme", "● [ . ] Action Required"] {
            assert!(Cli::Codex.asks_approval("› 1. Yes, proceed (y)\n", title), "{title}");
        }
        // Working, its reviewer deciding, its other lists, and the same words further up.
        for screen in [
            "• Working (3s • esc to interrupt)\n",
            "• Reviewing approval request (4s • esc to interrupt)\n  └ cargo test\n",
            "• Reviewing 2 approval requests (1s • esc to interrupt)\n  • cargo test\n",
            "  Select Model\n  Press enter to confirm or esc to go back\n",
            "✗ Request denied for codex to run cargo test\n",
            "  Side from main thread · ⌃/ to switch · ⌃c to close\n",
            "  Press enter to confirm or esc to cancel\n\n• Working (3s)\n\n› Ask Codex\n\n  GPT · /src/acme\n  ? for shortcuts\n",
            "",
        ] {
            assert!(!codex(screen), "{screen}");
        }
        assert!(Cli::Codex.reviews_approvals() && !Cli::Claude.reviews_approvals());
    }

    #[test]
    fn each_shows_when_it_asks_to_trust_its_folder() {
        // As Claude Code 2.1.308 and Codex 0.162 draw the question in a folder never trusted.
        let claude = " Accessing workspace:\n\n /src/acme\n\n Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source\n project, or work from your team). If not, take a moment to review what's in this folder first.\n\n Claude Code'll be able to read, edit, and execute files here.\n\n Security guide\n\n ❯ No, exit\n   Yes, I trust this folder\n\n Enter to confirm · Esc to cancel\n";
        let codex = "  Folder access\n  /src/acme\n\n  Trust this folder? Codex can read, edit, and run files here, subject to your permission settings. Folder settings\n  can run code automatically, even without a model request. Continue only if you trust these files. Your trust\n  decision will be saved.\n\n› 1. Trust and continue\n  2. Quit\n\n  enter continue · esc quit\n";
        let older = " Do you trust the files in this folder?\n\n /src/acme\n\n ❯ 1. Yes, proceed\n   2. No, exit\n";
        assert!(Cli::Claude.asks_trust(claude) && Cli::Claude.asks_trust(older));
        assert!(Cli::Codex.asks_trust(codex));
        // Each its own question only, and not once it's answered: the input, or a conversation
        // that mentions trust.
        assert!(!Cli::Claude.asks_trust(codex) && !Cli::Codex.asks_trust(claude));
        for screen in [
            "✻ Welcome to Claude Code\n\n> ",
            "> do you trust this folder?\n\n● Yes, it's your own repository.\n",
            "› Explain this codebase\n",
            "",
        ] {
            assert!(!Cli::Claude.asks_trust(screen) && !Cli::Codex.asks_trust(screen), "{screen}");
        }
    }

    #[test]
    fn claude_gets_its_hooks_as_settings_and_codex_as_overrides() {
        let exe = Path::new("/opt/taskman");
        let (cwd, repo) = (Path::new("/src/acme-wt"), Path::new("/src/acme"));
        let status = Path::new("/state/taskman/status/acme-1f/ENG-52.json");
        let session = |cli| hook::Session {
            ticket: "ENG-52",
            status,
            cwd,
            repo,
            name: "ENG-52",
            launch: "41-7",
            cli,
            version: None,
        };
        let claude = Cli::Claude.hooks(exe, &session(Cli::Claude));
        let line = statusline::Line::at_start(cwd, repo, status, "41-7");
        assert_eq!(line.own, statusline::Own::Quiet);
        let guarded = hook::Guarded::current();
        assert_eq!(claude, [hook::settings_json(exe, &guarded, &session(Cli::Claude), &line)]);
        let settings: Value = serde_json::from_str(&claude[0]).unwrap();
        assert!(settings["hooks"].is_object() && settings["permissions"].is_object());
        // The status line that reads the usage limits: the tests' home has no settings of its own.
        let command = settings["statusLine"]["command"].as_str().unwrap();
        assert!(command.starts_with("'/opt/taskman' statusline --status "), "{command}");
        assert!(command.ends_with(" --project '/src/acme-wt' --project '/src/acme'"), "{command}");
        // The unit tests' state folder, where their config is too.
        let state = store::state_dir().display().to_string();
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert!(deny.iter().any(|r| *r == format!("Edit(/{state}/**)")), "{deny:?}");
        let codex = Cli::Codex.hooks(exe, &session(Cli::Codex));
        let (server, hooks) = codex.split_last().unwrap();
        assert_eq!(hooks, hook::codex_config(exe, &session(Cli::Codex)));
        assert_eq!(Some(server), crate::mcp::codex_config(exe, &session(Cli::Codex)).as_ref());
        assert_eq!(Cli::Codex.limits_folder(), Some(Cli::Codex.home().join("sessions")));
        assert_eq!(Cli::Claude.limits_folder(), None);
        assert!(hooks.iter().all(|h| h.starts_with("hooks.")), "{codex:?}");
    }

    #[test]
    fn builds_each_clis_arguments() {
        let claude = Cli::Claude.args("ENG-52", "Brief", Some("abc"), &["{}".into()]);
        assert_eq!(
            claude,
            [
                "--resume",
                "abc",
                "--settings",
                "{}",
                "--name",
                "ENG-52",
                "--append-system-prompt",
                "Brief"
            ]
        );
        assert_eq!(
            Cli::Claude.args("ENG-52", "Brief", None, &["{}".into()])[..2],
            ["--settings", "{}"]
        );

        let codex = Cli::Codex.args(
            "ENG-52",
            "Say \"hi\"\nthen stop",
            Some("abc"),
            &["hooks.Stop=[]".into()],
        );
        assert_eq!(
            codex,
            [
                "-c",
                "hooks.Stop=[]",
                "-c",
                r#"developer_instructions="Say \"hi\"\nthen stop""#,
                "resume",
                "abc"
            ]
        );
        assert!(!Cli::Codex.args("ENG-52", "Brief", None, &[]).contains(&"resume".to_string()));
    }

    #[test]
    fn a_wait_for_events_isnt_a_task_under_way() {
        let tasks = |commands: &[Option<&str>]| {
            let tasks: Vec<_> = commands
                .iter()
                .map(|c| serde_json::json!({ "id": "b1", "type": "shell", "command": c }))
                .collect();
            Cli::Claude.background_tasks(&serde_json::json!({ "background_tasks": tasks }))
        };
        let wait = Some("taskman events --wait");
        assert_eq!(tasks(&[wait]), Some(0));
        assert_eq!(tasks(&[wait, Some("npm run dev"), None]), Some(2));
        assert_eq!(tasks(&[Some("taskman events --wait && npm run deploy")]), Some(1));
    }

    /// Claude Code's own lines around a command, shortened (2.1.355).
    #[test]
    fn finds_the_command_in_what_claude_gives_its_shell() {
        let script = |c: &str| {
            format!(
                "source /home/tester/.claude/shell-snapshots/snapshot-bash-1.sh 2>/dev/null || true \
                 && {{ 'eval' 'case \"$X\" in *) ;; esac' 2>/dev/null || :; }} && eval {c} < /dev/null \
                 && pwd -P >| /tmp/claude-1-cwd"
            )
        };
        let waits = |c: &str| {
            Cli::Claude.shell_command(&script(c)).is_some_and(|c| crate::events::is_wait(&c))
        };
        assert!(waits("'taskman events --wait'"));
        assert!(waits("'taskman events --wait --project '\"'\"'acme web'\"'\"''"));
        assert!(!waits("'taskman events --wait; npm run dev'"));
        // An `eval` of the command's own isn't Claude Code's.
        assert!(!waits(
            "'taskman events --wait && make deploy # eval \"taskman events --wait\" x'"
        ));
        assert!(!waits("'make deploy; eval \"taskman events --wait\" '"));
        assert!(!waits("'npm run dev; eval '\"'\"'taskman events --wait'\"'\"''"));
        assert_eq!(Cli::Claude.shell_command("npm run dev"), None);
        assert_eq!(Cli::Codex.shell_command(&script("'taskman events --wait'")), None);
    }

    #[test]
    fn builds_each_clis_fork_arguments() {
        let fork = |id, snapshot_off| ForkStart {
            source: "sid-src",
            id,
            message: "You're now ✦ tester",
            cwd: Path::new("/src/acme"),
            snapshot_off,
        };
        // Claude forks with the id taskman chose, and the source's recorded prompt left behind;
        // the first message is the prompt, last.
        assert_eq!(
            Cli::Claude.fork_args(
                "acme-tester",
                "Brief",
                &fork(Some("sid-new"), true),
                &["{}".into()]
            ),
            [
                "--resume",
                "sid-src",
                "--fork-session",
                "--session-id",
                "sid-new",
                "--system-prompt-snapshot",
                "off",
                "--settings",
                "{}",
                "--name",
                "acme-tester",
                "--append-system-prompt",
                "Brief",
                "You're now ✦ tester"
            ]
        );
        // A Claude that can't be told so gets neither option.
        let older = Cli::Claude.fork_args("acme-tester", "Brief", &fork(None, false), &[]);
        assert_eq!(older[..3], ["--resume", "sid-src", "--fork-session"]);
        assert!(!older.iter().any(|a| a == "--session-id" || a == "--system-prompt-snapshot"));
        // Codex's fork command, in the agent's folder, after the overrides.
        assert_eq!(
            Cli::Codex.fork_args(
                "acme-tester",
                "Brief",
                &fork(None, false),
                &["hooks.Stop=[]".into()]
            ),
            [
                "-c",
                "hooks.Stop=[]",
                "-c",
                r#"developer_instructions="Brief""#,
                "fork",
                "sid-src",
                "-C",
                "/src/acme",
                "You're now ✦ tester"
            ]
        );
        assert!(Cli::Claude.chooses_fork_id() && !Cli::Codex.chooses_fork_id());
    }

    #[test]
    fn says_when_a_cli_is_too_old_to_fork() {
        assert_eq!(
            Cli::Claude.cant_fork(Some("2.0.72")).as_deref(),
            Some(
                "Forking needs Claude Code 2.0.73 or newer, and this is 2.0.72: update it, then fork again"
            )
        );
        assert_eq!(Cli::Claude.cant_fork(Some("2.0.73")), None);
        assert_eq!(Cli::Claude.cant_fork(Some("2.1.314")), None);
        assert!(Cli::Codex.cant_fork(Some("0.80.9")).unwrap().contains("Codex 0.81.0 or newer"));
        assert_eq!(Cli::Codex.cant_fork(Some("0.166.0")), None);
        // Not known: it's tried.
        assert_eq!(Cli::Claude.cant_fork(None), None);
        assert_eq!(Cli::Claude.cant_fork(Some("2.1")), None);
    }

    #[test]
    fn a_fork_probe_needs_claudes_help() {
        let help = "  --system-prompt-snapshot <on|off>   Record the system prompt";
        let probe = |cli: Cli, help| cli.fork_probe(Some("1.0.0".into()), help);
        let off = probe(Cli::Claude, Some(help)).unwrap();
        assert_eq!(off, ForkProbe { version: Some("1.0.0".into()), snapshot_off: true });
        assert!(!probe(Cli::Claude, Some("  --resume <id>")).unwrap().snapshot_off);
        // No help text, so not known whether the fork could keep its own system prompt.
        for none in [None, Some(""), Some("\n")] {
            assert_eq!(
                probe(Cli::Claude, none),
                Err("Claude Code didn't answer --help in time; try again".into())
            );
        }
        // Codex records no system prompt: nothing to ask.
        assert!(!probe(Cli::Codex, None).unwrap().snapshot_off);
    }

    #[test]
    fn each_finds_only_its_own_transcripts() {
        assert_ne!(Cli::Claude.home(), Cli::Codex.home());
        for cli in Cli::ALL {
            assert!(!cli.has_conversation("sid-1"), "{cli:?}");
        }
        let claude = Cli::Claude.leave_transcript("sid-1");
        assert!(Cli::Claude.has_conversation("sid-1"));
        assert_eq!(Cli::Claude.transcript("sid-1"), Some(claude));
        assert!(!Cli::Codex.has_conversation("sid-1"), "each CLI has its own transcripts");
        // Codex keeps its transcripts in dated folders, named by the id after a dash.
        let codex = Cli::Codex.leave_transcript("sid-2");
        assert!(Cli::Codex.has_conversation("sid-2"));
        assert_eq!(Cli::Codex.transcript("sid-2"), Some(codex));
        assert_eq!(Cli::Codex.transcript("sid-3"), None);
        assert!(!Cli::Codex.has_conversation("d-2"), "only the whole id");
        assert!(!Cli::Claude.has_conversation("sid-2"));
    }

    #[test]
    fn finds_several_transcripts_in_one_look() {
        for cli in Cli::ALL {
            let (a, b) = (cli.leave_transcript("sid-a"), cli.leave_transcript("sid-b"));
            assert_eq!(cli.transcripts(&["sid-b", "sid-gone", "sid-a"]), [Some(b), None, Some(a)]);
            assert!(cli.has_conversation("sid-a") && !cli.has_conversation("sid-gone"));
        }
    }
}
