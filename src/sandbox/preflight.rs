//! The check a sandboxed session's start runs before anything starts (docs/design.md, "Sandboxed
//! sessions"): from the TUI's saved state, taken on the UI thread (`Snapshot`), it looks at the
//! machine once on a worker (`look_folder`, `look_machine`), and then judges what it saw in the
//! plan's order (`judge_folder`, `judge_machine`), refusing on anything it can't tell. Every
//! judgement is pure, over what was looked at. What it gives is the policy the launch is built
//! from (`Policy`); the pane and `taskman resume` build theirs from it alone.

use super::env::{self, Seen, Writable};
use super::{WriteList, readable, settings};
use crate::clone::{Found, Record, Stage};
use crate::jail::Programs;
use crate::store::Cli;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The oldest Claude Code a sandboxed session starts with: the one its settings, its sandbox's
/// keys and the loading of a project's files were checked against (`--setting-sources user`,
/// `sandbox.failIfUnavailable`, Bun's autoloading off). An older one may not know a key that
/// holds the session in, and would run it unsandboxed without a word.
pub const CLAUDE_FLOOR: &str = "2.1.346";

/// How long the repository check and git's probe may take: past it, the start is refused, as
/// it can't be told.
const GIT_LIMIT: Duration = Duration::from_secs(10);

/// What a start is judged by, from the TUI's saved state and memory: taken on the UI thread, so it
/// reads no more of the disk than an unsandboxed start does (whether there's a conversation to
/// resume, where taskman's own files are).
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The session's name, for messages.
    pub name: String,
    pub cli: Cli,
    /// The command its CLI runs as (`Cli::program`), found on `PATH` when it's a bare name.
    pub program: String,
    /// The project's main checkout.
    pub repo: PathBuf,
    /// The project's Folder setting is "Inside" (`WorktreePrefs::inside`).
    pub inside: bool,
    /// The folder the ticket's session starts in.
    pub cwd: PathBuf,
    /// The record the ticket points to, by id, and the record with that id, if any.
    pub clone_id: Option<String>,
    pub record: Option<Record>,
    /// Why the record it points to can't be used, when it's one taskman holds as it is
    /// (`App::held_why`).
    pub held: Option<String>,
    /// Every record's folder, as written and resolved: no session reads another's clone.
    pub clones: Vec<PathBuf>,
    /// Every project's checkout and every other ticket's worktree, whatever its project, made
    /// or being made (`App::not_shown`), which it doesn't read either.
    pub others: Vec<PathBuf>,
    /// The other projects, by name and checkout (among `others`), for what a refusal names.
    pub projects: Vec<(String, PathBuf)>,
    /// "Also readable" and "Also reachable", as saved.
    pub readable: Vec<String>,
    pub hosts: Vec<String>,
    /// The links in Claude Code's folder recorded as the user's, by name and what each says
    /// (`Project::sandbox_links`).
    pub links: Vec<(OsString, PathBuf)>,
    /// The variables taskman's accounts read their tokens from (`env:NAME`), every project's,
    /// held from the session's commands.
    pub accounts: Vec<String>,
    pub write: WriteList,
    /// The environment the session inherits: the TUI's.
    pub env: Vec<(OsString, OsString)>,
    /// The home folder, Claude Code's own folder (`Cli::home`) and the files it keeps its folders'
    /// settings in (`.claude.json`, and where it keeps them under other names).
    pub home: PathBuf,
    pub claude_home: PathBuf,
    pub claude_json: Vec<PathBuf>,
    /// taskman's own folders and files and the CLIs' own (`readable::Kept::own`).
    pub own: Vec<PathBuf>,
    /// The running taskman, which the session's hooks and status line run.
    pub exe: PathBuf,
}

/// What `look_folder` saw: the repository check, where the record's path leads, and what's
/// there.
#[derive(Debug, Clone)]
pub struct FolderLook {
    pub git_dir: Result<(), String>,
    pub resolved: Option<PathBuf>,
    pub found: Option<Found>,
    /// The clone's `.git` is a folder, not a link or a file (`dot_git`).
    pub dot_git: bool,
}

/// What `look_machine` saw, made and found.
#[derive(Debug, Clone)]
pub struct MachineLook {
    /// The CLI found apart from the write list, and what it says its version is.
    pub claude: Result<PathBuf, String>,
    /// Whether it's a program (None), or Claude Code's `cli.js` and the node program, resolved,
    /// that runs it in the cage (Some): Err with why it's neither (`cli_kind`).
    pub kind: Result<Option<PathBuf>, String>,
    pub version: Option<String>,
    pub writable: Vec<PathBuf>,
    pub programs: Result<Programs, String>,
    pub socat: Result<PathBuf, String>,
    /// The running taskman, resolved.
    pub exe: Option<PathBuf>,
    /// Whether the git found honours `GIT_CONFIG_COUNT` (`env::honours`); Err with why it couldn't
    /// be asked.
    pub probe: Result<bool, String>,
    /// Why taskman's jail doesn't run here with the programs found, if so (`jail::missing`):
    /// the cage takes the same bubblewrap, options and seccomp filter.
    pub jail: Option<String>,
    /// What keeps users from making namespaces here, if it can be told (`userns_off`), which
    /// decides what a jail that doesn't run tells the user.
    pub userns: Option<UsernsOff>,
    /// Why the project's repository refuses, if it does: its layout, and the drives its objects
    /// and taskman's state are on (`layout::refusal`).
    pub layout: Option<String>,
    pub drives: Result<Vec<PathBuf>, String>,
    pub settings: Vec<settings::File>,
    pub drop_ins: Result<(), String>,
    /// The managed MCP servers' files that are there (`settings::MANAGED_MCP`).
    pub managed_mcp: Vec<PathBuf>,
    pub claude_json: Vec<Result<Option<String>, String>>,
    /// The git author the user set, name and email, each empty when it isn't set (`author`).
    pub author: (String, String),
    /// Every project's git folders, by the project's name (`git_folders`); Err when one can't be
    /// found.
    pub gits: Result<Vec<(String, PathBuf)>, String>,
    pub seen: Seen,
}

/// What a sandboxed session starts with, every part of it checked: what its launch (its settings,
/// its environment and its hooks' command line) is built from.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    /// The clone it works in, as written and where it leads, and its record's id and branch.
    pub folder: PathBuf,
    pub real: PathBuf,
    pub record: String,
    pub branch: String,
    /// Its CLI, as the preflight found it and read its version: what's started.
    pub claude: PathBuf,
    /// The programs taskman's own commands for it run, and the sandbox's socat.
    pub programs: Programs,
    pub socat: PathBuf,
    /// The environment it starts from: the snapshot's, which was judged, without taskman's own
    /// variables (`TASKMAN_*`), as nothing of taskman's is available to it. Never the TUI's
    /// environment at its start, which wasn't.
    pub base: Vec<(OsString, OsString)>,
    /// What its environment changes from `base`: each variable set, or with None taken out.
    pub env: Vec<(OsString, Option<OsString>)>,
    /// "Also readable", where each leads; "Also reachable", as the sandbox takes them.
    pub readable: Vec<PathBuf>,
    /// The toolchain folders shown (`cage::toolchains`), each judged as "Also readable" is, and
    /// those left out, with why: the user didn't name them, so one that fails isn't a refusal.
    pub toolchains: Vec<PathBuf>,
    pub left_out: Vec<(PathBuf, String)>,
    /// The known entries of Claude Code's folder absent at its start (`offer::absent`), which
    /// the cage doesn't cover: what's made there meanwhile rests on the CLI's own rules.
    pub absent: Vec<String>,
    pub hosts: Vec<String>,
    /// The variables its commands don't see (`credentials.envVars`).
    pub held: Vec<String>,
    /// The plugins the user's settings name, each turned off for it (`enabledPlugins`).
    pub plugins: Vec<String>,
    /// What its cage is made from (`cage::build`), its folders made and the machine looked at
    /// (`ready`), with the CLI's program alone as its command line: the launch adds the rest.
    pub cage: super::cage::CageInputs,
}

/// The preflight, in its order: the folder, then what it needs of the machine, then what the
/// cage shows made ready. Runs commands and writes the clone's own folders, so on a worker, with
/// the session's claim held.
pub fn check(s: &Snapshot) -> Result<Policy, String> {
    judge_folder(s, &look_folder(s))?;
    let look = look_machine(s);
    judge_machine(s, &look).and_then(|p| ready(s, &look, p))
}

/// Step 9: makes ready what the cage of `policy` shows, as its verdict stands (`cage::prepare`):
/// its own folders, its home's files and the config folder's mounts as the folder is now, the
/// programs it runs and the machine's folders it shows. Last, as it writes; a folder that can't be
/// made refuses the start.
pub fn ready(s: &Snapshot, look: &MachineLook, mut policy: Policy) -> Result<Policy, String> {
    let c = &mut policy.cage;
    let host_json = s.claude_json.first().ok_or("taskman doesn't know Claude Code's own file")?;
    let (name, email) = &look.author;
    super::cage::prepare(&c.places, &c.clone, host_json, name, email)?;
    // Nothing of its last start's is taken as this one's: all but the Stop counter, which the
    // poll compares with what it last saw. Here, as a session can leave any number of names.
    crate::outbox::clear_start(&c.places.outbox()).map_err(|e| {
        format!("couldn't clear {}: {e}", crate::untrusted::path(&c.places.outbox()))
    })?;
    // The known entries absent at this start, which rest on Claude Code's own rules for this
    // session: looked at just before the mounts are decided.
    policy.absent = super::offer::absent(&c.cfg)?.into_iter().map(String::from).collect();
    c.config =
        super::cage::config_layout(&c.cfg, &c.places.config(), &c.places.claude_json(), &s.links)?;
    // The CLI where its link leads, as nothing else of the folder it's found in is shown; Claude
    // Code's `cli.js` (an npm install's) with its package's folder, whose files it loads, run by
    // the node the preflight judged (`cli_kind`), shown read-only where it leads.
    let cli = std::fs::canonicalize(&policy.claude).map_err(|e| {
        format!("couldn't find where {} leads: {e}", crate::untrusted::path(&policy.claude))
    })?;
    let script = std::fs::File::open(&cli).and_then(|mut f| {
        let mut start = [0u8; 2];
        std::io::Read::read_exact(&mut f, &mut start).map(|()| start == *b"#!")
    });
    match (script, look.kind.clone()?, cli.parent()) {
        (Ok(false), None, _) => {
            c.programs = vec![cli.clone(), c.taskman.clone()];
            c.cli = vec![cli.into_os_string()];
        }
        (Ok(true), Some(node), Some(package)) => {
            c.programs = vec![package.to_path_buf(), node.clone(), c.taskman.clone()];
            c.cli = vec![node.into_os_string(), cli.into_os_string()];
        }
        // It changed since it was judged.
        _ => {
            return Err(format!(
                "{} changed while it was checked; press Enter to try again",
                crate::untrusted::path(&policy.claude)
            ));
        }
    }
    c.look = super::cage::Look::here(&[&policy.toolchains[..], &policy.readable[..]].concat());
    // No link the last session left in its home takes a mount elsewhere on the host.
    let dests = super::cage::destinations(c);
    super::cage::unlink_on_the_way(&c.home, &c.places.home(), &dests)?;
    Ok(policy)
}

/// The git author the user set, as git run outside any repository finds it: name and email,
/// each empty when it isn't set, can't be read or isn't one line of text.
fn author(git: &Path, env: &[(OsString, OsString)]) -> (String, String) {
    let get = |key: &str| {
        let mut cmd = std::process::Command::new(git);
        cmd.env_clear().current_dir("/").args(["config", "--get", key]);
        // Only what says where the user's own configuration is.
        for name in ["HOME", "XDG_CONFIG_HOME", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_SYSTEM"] {
            if let Some(v) = var(env, name) {
                cmd.env(name, v);
            }
        }
        let out = crate::proc::run(&mut cmd, GIT_LIMIT).ok().filter(|o| o.status.success());
        let text = out.and_then(|o| String::from_utf8(o.stdout).ok()).unwrap_or_default();
        let line = text.strip_suffix('\n').unwrap_or(&text);
        let fits = line.len() <= 256 && !line.chars().any(char::is_control);
        if fits { line.to_string() } else { String::new() }
    };
    (get("user.name"), get("user.email"))
}

/// Looks at the record's folder and the repository, for `judge_folder`.
pub fn look_folder(s: &Snapshot) -> FolderLook {
    let git_dir = git_dir(&s.repo);
    let resolved = s.record.as_ref().and_then(|r| std::fs::canonicalize(&r.path).ok());
    let found = s.record.as_ref().map(|r| crate::clone::observe(r).at_path);
    let dot_git = s.record.as_ref().is_some_and(dot_git);
    FolderLook { git_dir, resolved, found, dot_git }
}

/// Whether `repo` is a repository taskman makes clones of, read from its files as git reads them
/// (`git::project_folders`). No git runs here: this step comes before the preflight has found a
/// git apart from the folders sessions write (`Programs::find_apart`) or cleared the environment,
/// and a `git` on the TUI's `PATH`, or a library `LD_PRELOAD` names, could be a session's.
fn git_dir(repo: &Path) -> Result<(), String> {
    let Err(e) = crate::git::project_folders(repo) else { return Ok(()) };
    let any = |name: &str| repo.join(name).symlink_metadata().is_ok();
    if repo.is_dir() && !any(".git") && !any("HEAD") {
        let shown = crate::untrusted::path(repo);
        return Err(format!(
            "{shown} isn't a git repository: turn Sandbox off for this project; it needs a git \
             repository"
        ));
    }
    Err(e.to_string())
}

/// Why a ticket with no clone doesn't start: added before Sandbox was turned on, it never got
/// one, and none is made for an open ticket. Added again, it gets one from its branch, where its
/// worktree was: so only once that's gone, which a close keeps while it holds work nothing else
/// does (`worktree::removal_check`).
pub const NO_CLONE: &str = "it has no clone, as it was added before Sandbox was on: turn Sandbox \
                            off for this project to work on it, or close it and add it again \
                            once its worktree is gone (a close keeps one with unpushed commits, \
                            or uncommitted or ignored files: push its branch and move those out \
                            first)";

/// The record of the clone `s`'s ticket points to: Err with why when it has none, or its record
/// is gone or can't be used.
fn record_of(s: &Snapshot) -> Result<&Record, String> {
    match (&s.clone_id, &s.record, &s.held) {
        (None, _, _) => Err(NO_CLONE.into()),
        (Some(_), Some(record), _) => Ok(record),
        (Some(_), None, Some(why)) => Err(why.clone()),
        (Some(_), None, None) => {
            Err("its clone's record is gone from tickets.json: close it and add it again".into())
        }
    }
}

/// Steps 1 and 2: the repository, and the folder the session starts in.
pub fn judge_folder(s: &Snapshot, look: &FolderLook) -> Result<(), String> {
    look.git_dir.clone()?;
    if s.inside {
        return Err("its project's Folder is Inside the checkout, which a sandboxed session \
                    doesn't read: set Folder to Beside the repo in the project's settings"
            .into());
    }
    let id = s.clone_id.as_ref().ok_or(NO_CLONE)?;
    let record = record_of(s)?;
    let shown = crate::untrusted::path(&record.path);
    if record.id != *id || record.owner.repo != s.repo {
        return Err("its clone's record isn't its own; close the ticket and add it again".into());
    }
    if record.stage != Stage::Ready {
        return Err(format!("its clone at {shown} isn't ready"));
    }
    if s.cwd != record.path {
        return Err(format!("it would start outside its clone at {shown}"));
    }
    judge_clone(record, look.resolved.as_deref(), look.found.as_ref(), look.dot_git)
}

/// Whether clone `record`'s folder is still its own: it leads where it was made (`resolved`), its
/// identity is the record's (`found`), unsealed, and its `.git` is a folder (`dot_git`), so the
/// CLI keys its settings for the folder by the clone's own path, not a repository its `.git`
/// would point to.
fn judge_clone(
    record: &Record,
    resolved: Option<&Path>,
    found: Option<&Found>,
    dot_git: bool,
) -> Result<(), String> {
    let shown = crate::untrusted::path(&record.path);
    // Its path goes into the sandbox's rules as a pattern (`//CLONE/**`), where these would match
    // other folders too.
    let glob = |p: &Path| p.to_string_lossy().contains(['*', '?', '[', ']', '{', '}']);
    if glob(&record.path) || glob(&record.real) {
        return Err(format!(
            "its clone's path, {shown}, holds a character the sandbox's rules read as a pattern \
             (* ? [ ] {{ }}): move the project to a folder whose path has none, or turn Sandbox \
             off for this project"
        ));
    }
    if resolved != Some(record.real.as_path()) {
        return Err(format!("{shown} leads somewhere other than its clone; move what's there"));
    }
    match found {
        Some(Found::Ours { sealed: false, token }) if *token || crate::clone::has_birth(record) => {
        }
        Some(Found::Ours { sealed: true, .. }) => {
            return Err(format!("its clone at {shown} is sealed"));
        }
        Some(Found::Unknown(why)) => return Err(why.clone()),
        Some(Found::Absent) => return Err(format!("its clone at {shown} is gone")),
        _ => return Err(crate::clone::not_ours(record, true)),
    }
    if !dot_git {
        return Err(format!(
            "the .git in its clone at {shown} isn't a folder, as taskman made it: close the ticket \
             and add it again"
        ));
    }
    Ok(())
}

/// Whether clone `record`'s `.git` is a folder, not a link or a `gitdir:` file.
fn dot_git(record: &Record) -> bool {
    std::fs::symlink_metadata(record.real.join(".git")).is_ok_and(|m| m.is_dir())
}

/// What the preflight checked by path, checked again as the session starts (`App::preflown`), as
/// they can change meanwhile: the policy is the record's, and the clone is still its own
/// (`judge_clone`). On the UI thread: a few calls on a local disk, as a clone on a Windows drive
/// is refused. The folder is looked at once more just before the session's spawned
/// (`App::spawn_session`).
pub fn at_launch(record: &Record, p: &Policy) -> Result<(), String> {
    if record.id != p.record || record.path != p.folder {
        return Err("its clone changed since it was checked; press Enter to try again".into());
    }
    let resolved = std::fs::canonicalize(&record.path).ok();
    let found = crate::clone::observe(record).at_path;
    judge_clone(record, resolved.as_deref(), Some(&found), dot_git(record))
}

/// Looks at what the session needs of the machine, for `judge_machine`: the CLI, the programs,
/// git's probe, the drives, the settings files, the CLI's own file, and where every path the
/// environment, the settings and the project name leads.
pub fn look_machine(s: &Snapshot) -> MachineLook {
    let state = s.write.state();
    let writable = s.write.look();
    let path = var(&s.env, "PATH").unwrap_or_default();
    let claude = find_cli(&s.program, &path, &writable);
    let version = (claude.as_ref().ok())
        .and_then(|c| version(c, &s.env, &super::path_apart(&path, &writable).ok()?, state));
    let kind = match &claude {
        Ok(c) => cli_kind(c, &path, &writable),
        Err(_) => Ok(None),
    };
    let programs = Programs::find_apart(&path, &writable);
    let socat = super::resolve_apart("socat", &path, &writable)
        .and_then(|p| p.ok_or_else(|| "socat isn't installed".to_string()));
    let exe = std::fs::canonicalize(&s.exe).ok();
    let probe = programs.as_ref().map_or(Ok(false), |p| probe(&p.git, state));
    let host = programs.as_ref().ok().map(|p| crate::jail::Host {
        programs: p.clone(),
        state: state.to_path_buf(),
        home: s.home.clone(),
    });
    let jail = host.as_ref().and_then(|h| crate::jail::missing_within(h, GIT_LIMIT));
    let layout = match (&host, &s.record) {
        (Some(h), Some(r)) => super::layout::refusal(h, &s.repo, &r.id),
        _ => None,
    };
    let author = programs.as_ref().map(|p| author(&p.git, &s.env)).unwrap_or_default();
    // Each policy folder the CLI may read, with its drop-ins: Err when one can't be listed.
    let policies: Result<Vec<(PathBuf, Vec<PathBuf>)>, String> = settings::policy_folders(&s.env)
        .and_then(|folders| {
            let listed =
                |f: PathBuf| settings::drop_ins(&f.join(settings::DROP_INS)).map(|i| (f, i));
            folders.into_iter().map(listed).collect()
        });
    let files: Vec<settings::File> =
        settings::files(&s.claude_home, policies.as_deref().unwrap_or(&[]))
            .into_iter()
            .map(|(path, managed)| settings::File::read(path, managed))
            .collect();
    let managed_mcp = (settings::policy_folders(&s.env).unwrap_or_default().into_iter())
        .map(|f| f.join(settings::MANAGED_MCP))
        .filter(|f| std::fs::symlink_metadata(f).is_ok())
        .collect();
    let claude_json = (s.claude_json.iter())
        .map(|f| settings::read_capped(f, settings::CLAUDE_JSON_MOST))
        .collect();
    let readable: Vec<PathBuf> =
        s.readable.iter().filter_map(|t| super::readable(t, &s.home, &s.repo).ok()).collect();
    let gits = git_folders(s);
    let mut paths: Vec<PathBuf> = env::named(&s.env);
    paths.extend(gits.iter().flatten().map(|(_, g)| g.clone()));
    paths.extend(HOMES.iter().filter_map(|n| var(&s.env, n)).map(PathBuf::from));
    paths.extend(settings::named(&files));
    paths.extend(readable);
    paths.extend(super::cage::toolchains(&s.home));
    paths.extend(readable::socket_places(&s.env, uid()));
    paths.extend([s.home.clone(), s.repo.clone()]);
    paths.extend(s.own.iter().cloned());
    paths.extend(s.clones.iter().cloned());
    paths.extend(s.others.iter().cloned());
    paths.push(s.claude_home.clone());
    paths.extend(writable.iter().cloned());
    MachineLook {
        claude,
        kind,
        version,
        writable,
        programs,
        socat,
        exe,
        probe,
        jail,
        userns: userns_off(),
        layout,
        drives: super::drives(),
        settings: files,
        drop_ins: policies.map(|_| ()),
        managed_mcp,
        claude_json,
        author,
        gits,
        seen: Seen::look(paths.iter().map(PathBuf::as_path)),
    }
}

/// Every project's git folders, its own (named "") and the others', by the project's name
/// (`git::project_git_folders`). A `.git` file can put them anywhere: a linked worktree's common
/// folder under `/opt`, say, which a default toolchain folder would show with the project's
/// objects, refs and config. Err when one can't be found, as it could be anywhere; a folder seen to
/// hold no git (an agent's folder-only project) has none.
fn git_folders(s: &Snapshot) -> Result<Vec<(String, PathBuf)>, String> {
    let own = (String::new(), s.repo.clone());
    let mut out = Vec::new();
    for (name, repo) in std::iter::once(&own).chain(&s.projects) {
        match crate::git::project_git_folders(repo) {
            // The common folder first, the repository itself, which a refusal names as it's met.
            Ok(gits) => out.extend(gits.into_iter().rev().map(|g| (name.clone(), g))),
            Err(_) if crate::git::plain_folder(repo) => {}
            Err(e) => {
                return Err(format!(
                    "couldn't find the git folders of the project at {}, which a sandboxed \
                     session mustn't read: {e}; mount its drive, or remove the project",
                    crate::untrusted::path(repo)
                ));
            }
        }
    }
    Ok(out)
}

/// The CLI `program` names (`Cli::program`): a full path as it is, a bare name found on `path`,
/// each apart from the write list (`resolve_apart`), which a session could put a `claude` of its
/// own in.
fn find_cli(program: &str, path: &OsStr, writable: &[PathBuf]) -> Result<PathBuf, String> {
    let given = Path::new(program);
    let (name, path) = match given.is_absolute() {
        true => (program, OsStr::new("/")),
        false if program.contains('/') => {
            return Err(format!(
                "the CLI's command, {}, isn't a full path or a bare name, so it could be one a \
                 session made: set it to a full path",
                crate::untrusted::line(program)
            ));
        }
        false => (program, path),
    };
    super::resolve_apart(name, path, writable)?.ok_or_else(|| {
        format!("{} isn't installed where taskman can find it", crate::untrusted::line(program))
    })
}

/// The start of an ELF file, a program.
const ELF: &[u8] = b"\x7fELF";

/// The name in Claude Code's npm package's `package.json`.
const PACKAGE: &str = "@anthropic-ai/claude-code";

/// What the CLI found, `claude`, is, by what it leads to: Ok(None) for a program (ELF), or
/// Ok(Some) for Claude Code's `cli.js` (an npm install's: its `package.json` names `PACKAGE`), with
/// node, a program found on `path` apart from the write list (`resolve_apart`), where it leads:
/// the cage runs that node with `cli.js`, never the script's own `#!` line, which would look for
/// node on the cage's `PATH`. Err for anything else: a script, such as a version manager's shim,
/// which could run whatever it names as the session starts, outside the sandbox.
fn cli_kind(claude: &Path, path: &OsStr, writable: &[PathBuf]) -> Result<Option<PathBuf>, String> {
    let shown = crate::untrusted::path(claude);
    let start = |p: &Path| -> Result<Vec<u8>, String> {
        let mut head = Vec::new();
        std::fs::File::open(p)
            .and_then(|f| std::io::Read::read_to_end(&mut std::io::Read::take(f, 256), &mut head))
            .map_err(|e| format!("couldn't read {}: {e}", crate::untrusted::path(p)))?;
        Ok(head)
    };
    let real = std::fs::canonicalize(claude)
        .map_err(|e| format!("couldn't find where {shown} leads: {e}"))?;
    let head = start(&real)?;
    if head.starts_with(ELF) {
        return Ok(None);
    }
    let line = head.split(|b| *b == b'\n').next().unwrap_or_default();
    let by_node = line.starts_with(b"#!") && (line.ends_with(b"/node") || line.ends_with(b" node"));
    let package = real.parent().map(|p| p.join("package.json"));
    let named = package.as_deref().and_then(|p| settings::read_capped(p, 1 << 20).ok().flatten());
    let claude_code = named
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .is_some_and(|v| v["name"] == PACKAGE);
    if by_node && real.file_name().is_some_and(|n| n == "cli.js") && claude_code {
        let node = super::resolve_apart("node", path, writable)?.ok_or(
            "Claude Code's cli.js needs node, which isn't on PATH apart from what sandboxed \
             sessions can write: install node, or Claude Code's native build",
        )?;
        let real_node = std::fs::canonicalize(&node).map_err(|e| {
            format!("couldn't find where {} leads: {e}", crate::untrusted::path(&node))
        })?;
        // A version manager's shim can be a link to its own program (mise's, volta's), which
        // works out what to run from the name it's run by: run as itself, with cli.js, it could
        // run what the clone's files name.
        let named_node = real_node.file_name().is_some_and(|n| n == "node" || n == "nodejs");
        if !named_node {
            return Err(format!(
                "{} leads to {}, which isn't node but another program, such as a version \
                 manager's: point PATH at the real node, or install Claude Code's native build",
                crate::untrusted::path(&node),
                crate::untrusted::path(&real_node)
            ));
        }
        if start(&real_node)?.starts_with(ELF) {
            return Ok(Some(real_node));
        }
        return Err(format!(
            "{} isn't a program but a script, which runs node for Claude Code: point PATH at the \
             real node, or install Claude Code's native build",
            crate::untrusted::path(&node)
        ));
    }
    Err(format!(
        "{shown} isn't Claude Code's program but a script, such as a version manager's shim, \
         which could run anything as the session starts: install Claude Code's native build, or \
         point PATH at the real program"
    ))
}

/// What `claude --version` is run with of the TUI's environment.
const VERSION_ENV: [&str; 4] = ["PATH", "HOME", "CLAUDE_CONFIG_DIR", "LANG"];

/// The environment `claude --version` runs with: `env`'s `VERSION_ENV`, with `PATH` as `path`
/// (`path_apart`), so an interpreter its script names (`#!/usr/bin/env node`) isn't one a session
/// put in a folder it writes.
fn version_env(env: &[(OsString, OsString)], path: &OsStr) -> Vec<(OsString, OsString)> {
    let mut kept: Vec<(OsString, OsString)> = (env.iter())
        .filter(|(k, _)| k != "PATH" && VERSION_ENV.iter().any(|n| k == n))
        .cloned()
        .collect();
    kept.push(("PATH".into(), path.to_os_string()));
    kept
}

/// What `claude --version` says, run from `dir` (the state folder, never the clone) with only the
/// variables of `env` that say where things are (`VERSION_ENV`): the rest isn't judged yet, and
/// one such as `LD_PRELOAD` could run a clone's file before it is.
fn version(
    claude: &Path,
    env: &[(OsString, OsString)],
    path: &OsStr,
    dir: &Path,
) -> Option<String> {
    let mut cmd = std::process::Command::new(claude);
    let kept = version_env(env, path);
    cmd.env_clear().envs(kept).current_dir(dir).arg("--version");
    let out = crate::proc::run(&mut cmd, Duration::from_secs(5)).ok()?;
    crate::util::parse_version(&String::from_utf8_lossy(&out.stdout))
}

/// Asks `git` whether it honours `GIT_CONFIG_COUNT` (`env::PROBE`), in folder `dir`, with nothing
/// of the environment but the probe's: Err with why when git couldn't be asked (it didn't start,
/// took too long or was stopped by a signal), which says nothing of its version.
fn probe(git: &Path, dir: &Path) -> Result<bool, String> {
    let mut cmd = std::process::Command::new(git);
    cmd.env_clear().envs(env::probe_env()).env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").current_dir(dir);
    cmd.args(["config", "--get", env::PROBE.0]);
    let out = crate::proc::run(&mut cmd, GIT_LIMIT).map_err(|e| e.to_string())?;
    if out.status.code().is_none() {
        return Err(format!("it was stopped: {}", out.status));
    }
    Ok(env::honours(&out.stdout))
}

/// Where the CLI finds the user's settings and its own file (`judge_machine`).
const HOMES: [&str; 2] = ["HOME", "CLAUDE_CONFIG_DIR"];

/// Steps 4 to 8, in order: the machine, the user's and managed settings, "Also readable", then
/// the policy. There's no step 3 now: the cage has a `/tmp` of its own, so taskman makes the
/// session no temporary folder.
pub fn judge_machine(s: &Snapshot, look: &MachineLook) -> Result<Policy, String> {
    let record = record_of(s)?;
    // 4. The machine: the CLI, the programs, the environment, git's pins and the drives.
    let claude = look.claude.clone()?;
    look.kind.clone()?;
    cli(s.cli, look.version.as_deref())?;
    let writable = Writable(&look.writable);
    let programs = look.programs.clone().map_err(|why| jail_refusal(&why, look.userns))?;
    if let Some(why) = &look.jail {
        return Err(jail_refusal(why, look.userns));
    }
    if let Some(why) = &look.layout {
        return Err(why.clone());
    }
    let socat = look.socat.clone()?;
    let inside = |p: &Path| look.writable.iter().any(|w| p.starts_with(w));
    match &look.exe {
        Some(exe) if !inside(exe) && !inside(&s.exe) => {}
        Some(_) => {
            return Err(format!(
                "taskman itself ({}) is in a folder a sandboxed session can write",
                crate::untrusted::path(&s.exe)
            ));
        }
        None => {
            return Err("taskman couldn't find its own program; if it was updated since it \
                        started, restart taskman"
                .into());
        }
    }
    // Where the CLI finds the user's settings and its own file: a value taskman can't compare, or
    // one the session can write, as written or where its links lead, would have it read other
    // files than the ones checked here.
    for name in HOMES {
        let Some(value) = var(&s.env, name) else { continue };
        let at = Path::new(&value);
        let real = look.seen.real(at);
        let why = if !at.is_absolute() {
            "isn't a full path, so taskman can't tell which settings Claude Code would read"
        } else if writable.holds(at, real) {
            "is in a folder a sandboxed session can write, as written or where its links lead, \
             so the session could change the settings Claude Code reads"
        } else if real.is_none() {
            "isn't a folder taskman can follow to its end, so it can't tell which settings Claude \
             Code would read"
        } else {
            continue;
        };
        return Err(format!(
            "{name} {why}; change it where taskman starts, or turn Sandbox off for this project"
        ));
    }
    // A login other than the config folder's, which a sandboxed session uses alone.
    let login = settings::LOGIN_VARS.iter().find(|n| var(&s.env, n).is_some_and(|v| !v.is_empty()));
    if let Some(name) = login {
        return Err(format!(
            "{name} is set where taskman starts, a login other than a Claude account's or \
             another place to send it, and sandboxed sessions use only the login in Claude Code's folder: unset it and run \
             /login with a Claude account, or turn Sandbox off for this project"
        ));
    }
    let mut changes = Vec::new();
    for (name, value) in &s.env {
        let judged = env::judge(name, value, &look.seen, &writable).map_err(|why| {
            format!("{why}; change it where taskman starts, or turn Sandbox off for this project")
        })?;
        if let Some(f) = judged {
            changes.push((name.clone(), Some(f.value)));
        }
    }
    let git = crate::untrusted::path(&programs.git);
    if let Err(why) = &look.probe {
        return Err(format!(
            "taskman couldn't ask {git} whether it takes settings from its environment ({why}): \
             try again"
        ));
    }
    if look.probe == Ok(false) {
        return Err(format!(
            "{} doesn't take settings from its environment (GIT_CONFIG_COUNT, git 2.31 or later), \
             which keeps the CLI's own git from running the clone's programs: install a newer git",
            git
        ));
    }
    changes.extend(env::git_pins(&s.env)?);
    let drives = look.drives.clone()?;
    // 5. The user's and managed settings, and the CLI's own file.
    look.drop_ins.clone()?;
    if let Some(file) = look.managed_mcp.first() {
        return Err(format!(
            "{} gives every Claude session MCP servers, which would run outside the sandbox: ask \
             your administrator, or turn Sandbox off for this project",
            crate::untrusted::path(file)
        ));
    }
    let hosts = (s.hosts.iter())
        .map(|h| super::host(h).map_err(|e| format!("Also reachable: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let given = settings::Given { clone: &[&record.path, &record.real], hosts: &hosts };
    if let Some(why) = settings::refusal(&look.settings, &look.seen, &writable, &given) {
        return Err(why);
    }
    let clone = [record.path.as_path(), record.real.as_path()];
    for (file, text) in s.claude_json.iter().zip(&look.claude_json) {
        if let Some(why) = settings::claude_json_refusal(file, text, &clone) {
            return Err(why);
        }
    }
    // 6. "Also readable", judged in full.
    let gits = look.gits.clone()?;
    let own = [&s.own[..], &readable::shared_temps(&s.env, uid())[..]].concat();
    let kept = readable::Kept {
        home: &s.home,
        own: &own,
        repos: &[&[s.repo.clone()][..], &s.others[..], &s.clones[..]].concat(),
        projects: &s.projects,
        gits: &gits,
        drives: &drives,
        sockets: &readable::socket_places(&s.env, uid()),
    };
    let mut reads = Vec::new();
    for text in &s.readable {
        let path =
            super::readable(text, &s.home, &s.repo).map_err(|e| format!("Also readable: {e}"))?;
        reads.extend(readable::judge(&path, &look.seen, &kept)?);
    }
    let (mut toolchains, mut left_out) = (Vec::new(), Vec::new());
    for path in super::cage::toolchains(&s.home) {
        match readable::toolchain(&path, &look.seen, &kept) {
            // Where it leads, as "Also readable" is shown: what was judged.
            Ok(Some(real)) => toolchains.push(real),
            Ok(None) => {}
            Err(why) => left_out.push((path, why)),
        }
    }
    // 7. The policy: what's held, and the plugins turned off.
    let held = held(&s.accounts, &s.env, &look.settings);
    let plugins = settings::plugins(&look.settings);
    // 8. What its hooks are told, on their command line, comes from these. The settings name the
    // clone as it is: one they can't hold would leave it unopened.
    for p in [&record.path, &record.real] {
        if super::plain(p).is_none() {
            return Err(unheld(p));
        }
    }
    let exe = look.exe.clone().ok_or("taskman couldn't find its own program")?;
    let base: Vec<(OsString, OsString)> = (s.env.iter())
        .filter(|(k, _)| !k.as_encoded_bytes().starts_with(b"TASKMAN_"))
        .cloned()
        .collect();
    let cage = super::cage::CageInputs {
        taskman: exe,
        bwrap: programs.bwrap.clone(),
        home: s.home.clone(),
        places: super::cage::Places { root: crate::clone::own_folder(s.write.state(), &record.id) },
        cfg: s.claude_home.clone(),
        config: Vec::new(),
        clone: record.path.clone(),
        programs: Vec::new(),
        cli: Vec::new(),
        look: super::cage::Look::default(),
        env: base.clone(),
    };
    Ok(Policy {
        folder: record.path.clone(),
        real: record.real.clone(),
        record: record.id.clone(),
        branch: record.branch.clone(),
        claude,
        programs,
        socat,
        base,
        env: changes,
        readable: reads,
        toolchains,
        left_out,
        // Looked at as the cage is made ready (`ready`).
        absent: Vec::new(),
        hosts,
        held,
        plugins,
        cage,
    })
}

/// Why a start is refused for path `p`, which the sandbox's settings can't name as it is.
fn unheld(p: &Path) -> String {
    format!(
        "{} isn't a full path, or has a character the sandbox's settings can't hold \
         (* ? [ ] {{ }} \\ or a line break): rename or move it, or turn Sandbox off for this \
         project",
        crate::untrusted::path(p)
    )
}

/// What keeps users from making namespaces, as the kernel's switches say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsernsOff {
    /// Ubuntu's AppArmor, for programs without a profile that lets them
    /// (`kernel.apparmor_restrict_unprivileged_userns=1`).
    AppArmor,
    /// Debian's switch, on by default since Debian 11 (`kernel.unprivileged_userns_clone=0`).
    Debian,
}

/// What keeps users from making namespaces here, read from the kernel's switches; None when
/// neither does (or can't be read), as in a container.
fn userns_off() -> Option<UsernsOff> {
    let is = |name: &str, v: &str| {
        std::fs::read_to_string(format!("/proc/sys/kernel/{name}")).is_ok_and(|t| t.trim() == v)
    };
    if is("unprivileged_userns_clone", "0") {
        Some(UsernsOff::Debian)
    } else if is("apparmor_restrict_unprivileged_userns", "1") {
        Some(UsernsOff::AppArmor)
    } else {
        None
    }
}

/// Why a start is refused when taskman's jail doesn't run here (`jail::missing`), with what to do:
/// a newer bubblewrap, or Sandbox off. When namespaces are what's missing, what's off (`userns`),
/// and never a machine-wide switch to turn: that's for whoever runs the machine. Where Ubuntu's
/// AppArmor is why, the guide's profile for bubblewrap.
fn jail_refusal(why: &str, userns: Option<UsernsOff>) -> String {
    let what = match why.contains("namespace") && !why.contains("shares taskman's") {
        false => "",
        true => match userns {
            Some(UsernsOff::AppArmor) => {
                "; Ubuntu's AppArmor keeps programs from making namespaces: give bubblewrap a \
                 profile that lets it, as taskman's guide shows (Sandboxed sessions, When a start \
                 is refused)"
            }
            Some(UsernsOff::Debian) => {
                "; unprivileged user namespaces are off here (kernel.unprivileged_userns_clone=0), \
                 and sandboxed sessions need them: turning them on is a choice for the whole \
                 machine, for whoever turned them off"
            }
            None => {
                "; users can't make namespaces here, and sandboxed sessions need them: that's a \
                 choice for the whole machine, for whoever runs it"
            }
        },
    };
    format!(
        "sandboxed sessions run in taskman's jail, which doesn't run here: {why}{what}; or turn \
         Sandbox off for this project"
    )
}

/// Step 4's check of the CLI: Claude Code, at least `CLAUDE_FLOOR`, answering its version.
fn cli(cli: Cli, version: Option<&str>) -> Result<(), String> {
    if cli != Cli::Claude {
        return Err(format!(
            "sandboxed sessions run Claude Code, not {}: choose Claude Code for this project, or \
             turn Sandbox off",
            cli.label()
        ));
    }
    let floor = crate::update::parse(CLAUDE_FLOOR);
    match version.and_then(crate::update::parse) {
        Some(v) if Some(v) >= floor => Ok(()),
        Some(_) => Err(format!(
            "Claude Code {} is older than {CLAUDE_FLOOR}, which sandboxed sessions need: update \
             it (claude update)",
            crate::untrusted::line(version.unwrap_or_default())
        )),
        None => Err("Claude Code didn't say its version, so taskman can't tell it holds a \
                     sandboxed session in"
            .into()),
    }
}

/// The words that mark an environment variable as a secret, in its name.
const SECRET_WORDS: [&str; 12] = [
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "CREDENTIAL",
    "CREDS",
    "KEY",
    "PRIVATE",
    "COOKIE",
    "WEBHOOK",
    "CONNECTION_STRING",
];

/// The endings and whole names that mark one too: a personal access token, a connection string
/// with its password in it. `AUTH` only as a word of its own (`DOCKER_AUTH_CONFIG`), not inside
/// one: `GIT_AUTHOR_NAME`, which commits need.
const SECRET_ENDS: [&str; 6] = ["_PAT", "_DSN", "_PASS", "_PWD", "_JWT", "_AUTH"];
const SECRET_NAMES: [&str; 5] =
    ["DATABASE_URL", "REDIS_URL", "MONGODB_URI", "MONGO_URL", "POSTGRES_URL"];

/// Whether variable `name` reads as a secret's.
fn secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    SECRET_WORDS.iter().any(|w| upper.contains(w))
        || SECRET_ENDS.iter().any(|e| upper.ends_with(e))
        || upper.starts_with("AUTH_")
        || upper.contains("_AUTH_")
        || SECRET_NAMES.contains(&upper.as_str())
}

/// The variables a session's commands don't see: its tracker's account variables, and every
/// variable named like a secret in the environment it inherits and in the settings' `env` blocks.
/// Each a name the CLI's settings take, once, in order.
fn held(
    accounts: &[String],
    env: &[(OsString, OsString)],
    files: &[settings::File],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let inherited = env.iter().filter_map(|(k, _)| k.to_str()).filter(|k| secret(k));
    let set = files.iter().flat_map(settings::env_names).filter(|k| secret(k));
    for name in accounts.iter().cloned().chain(inherited.map(String::from)).chain(set) {
        if crate::store::is_env_name(&name) && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Variable `name` in `env`.
fn var(env: &[(OsString, OsString)], name: &str) -> Option<OsString> {
    env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

fn uid() -> u32 {
    // SAFETY: getuid reads no memory and can't fail.
    unsafe { libc::getuid() }
}

#[cfg(test)]
pub(crate) mod tests;
