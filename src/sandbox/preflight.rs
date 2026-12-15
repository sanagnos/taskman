//! The check a sandboxed session's start runs before anything starts (docs/design.md, "Sandboxed
//! sessions"): from the TUI's saved state, taken on the UI thread (`Snapshot`), it looks at the
//! machine once on a worker (`look_folder`, `look_machine`), and then judges what it saw in the
//! plan's order (`judge_folder`, `judge_machine`), refusing on anything it can't tell. Every
//! judgement is pure, over what was looked at. What it gives is the policy the launch is built
//! from (`Policy`); the pane and `taskman resume` build theirs from it alone.

use super::env::{self, Seen, Writable};
use super::{WriteList, readable, settings, temp};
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
    /// Every record's folder, as written and resolved: no session reads another's clone.
    pub clones: Vec<PathBuf>,
    /// The project's other tickets' folders (its worktrees), which it doesn't read either.
    pub others: Vec<PathBuf>,
    /// "Also readable" and "Also reachable", as saved.
    pub readable: Vec<String>,
    pub hosts: Vec<String>,
    /// It starts a new conversation, so it gets a new temporary folder.
    pub fresh: bool,
    /// The variables taskman's accounts read their tokens from (`env:NAME`), every project's,
    /// held from the session's commands.
    pub accounts: Vec<String>,
    pub write: WriteList,
    /// The environment the session inherits: the TUI's.
    pub env: Vec<(OsString, OsString)>,
    /// The TUI's `TMUX`, which the session doesn't inherit: its server's socket is hidden.
    pub tmux: Option<OsString>,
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
    /// The temporary folders' root and the session's own folder in it, by name, and the shared
    /// folders made ready.
    pub temp: Result<(PathBuf, String), String>,
    pub shared: Result<(), String>,
    /// The CLI found apart from the write list, and what it says its version is.
    pub claude: Result<PathBuf, String>,
    pub version: Option<String>,
    pub writable: Vec<PathBuf>,
    pub programs: Result<Programs, String>,
    pub socat: Result<PathBuf, String>,
    /// The running taskman, resolved.
    pub exe: Option<PathBuf>,
    /// Whether the git found honours `GIT_CONFIG_COUNT` (`env::honours`).
    pub probe: bool,
    pub drives: Result<Vec<PathBuf>, String>,
    pub settings: Vec<settings::File>,
    pub drop_ins: Result<(), String>,
    pub claude_json: Vec<Result<Option<String>, String>>,
    /// The git author the user set, name and email, each empty when it isn't set (`author`).
    pub author: (String, String),
    /// The temporary folders, which hold other sessions' files (`temp::Places::folders`).
    pub temps: Vec<PathBuf>,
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
    /// The project's checkout, which it doesn't read, as written and resolved.
    pub checkout: Vec<PathBuf>,
    /// The temporary folders' root, and its own folder in it by name; the shared folders, which
    /// it doesn't read.
    pub temp_root: PathBuf,
    pub temp: String,
    pub shared: Vec<PathBuf>,
    /// What its commands don't read besides: the home folder (each as written and resolved), the
    /// folders Windows drives are on, and where the user's unix sockets are (`socket_places`).
    pub hidden: Vec<PathBuf>,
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
    pub hosts: Vec<String>,
    /// The variables its commands don't see (`credentials.envVars`).
    pub held: Vec<String>,
    /// The plugins the user's settings name, each turned off for it (`enabledPlugins`).
    pub plugins: Vec<String>,
    /// What its cage is made from (`cage::build`), its folders made and the machine looked at
    /// (`ready`), with the CLI's program alone as its command line: the launch adds the rest.
    pub cage: super::cage::CageInputs,
}

/// What a preflight found: the session's temporary folder in its root, by name, when it was made
/// ready (saved on the record whatever the verdict, so no folder is left that nothing names), and
/// the verdict.
#[derive(Debug)]
pub struct Checked {
    pub temp: Option<(PathBuf, String)>,
    pub verdict: Result<Policy, String>,
}

/// The preflight, in its order: the folder, then what it needs of the machine. Runs commands and
/// makes the session's temporary folder, so on a worker, with the session's claim held.
pub fn check(s: &Snapshot) -> Checked {
    if let Err(why) = judge_folder(s, &look_folder(s)) {
        return Checked { temp: None, verdict: Err(why) };
    }
    let look = look_machine(s);
    let verdict = judge_machine(s, &look).and_then(|p| ready(s, &look, p));
    Checked { temp: look.temp.clone().ok(), verdict }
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
    // No link of the user's is recorded until the offer, when Sandbox is turned on, notes them.
    let links = [];
    c.config =
        super::cage::config_layout(&c.cfg, &c.places.config(), &c.places.claude_json(), &links)?;
    // The CLI where its link leads, as nothing else of the folder it's found in is shown; a script
    // (an npm install's) with its package's folder, whose files it loads.
    let cli = std::fs::canonicalize(&policy.claude).map_err(|e| {
        format!("couldn't find where {} leads: {e}", crate::untrusted::path(&policy.claude))
    })?;
    let script = std::fs::File::open(&cli).and_then(|mut f| {
        let mut start = [0u8; 2];
        std::io::Read::read_exact(&mut f, &mut start).map(|()| start == *b"#!")
    });
    let shown = match (script, cli.parent()) {
        (Ok(true), Some(package)) => package.to_path_buf(),
        _ => cli.clone(),
    };
    c.programs = vec![shown, c.taskman.clone()];
    c.cli = vec![cli.into_os_string()];
    c.look = super::cage::Look::here(&s.home, &policy.readable);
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

/// Whether `repo` is definitely a repository: `git rev-parse --git-dir` answered, in time.
fn git_dir(repo: &Path) -> Result<(), String> {
    let shown = crate::untrusted::path(repo);
    let mut cmd = std::process::Command::new("git");
    cmd.args(["rev-parse", "--git-dir"]).current_dir(repo);
    match crate::proc::run(&mut cmd, GIT_LIMIT) {
        Ok(out) if out.status.success() => Ok(()),
        Ok(_) => Err(format!("{shown} isn't a git repository")),
        Err(e) => Err(format!(
            "taskman couldn't tell whether {shown} is a git repository ({e}); press Enter to try \
             again"
        )),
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
    let (Some(id), Some(record)) = (&s.clone_id, &s.record) else {
        return Err("it has no clone yet".into());
    };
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
/// they can change meanwhile: the policy is the record's, the clone is still its own
/// (`judge_clone`), and the session's temporary folder is still a private folder of the user's.
/// On the UI thread: a few calls on a local disk, as a clone on a Windows drive is refused. The
/// folder is looked at once more just before the session's spawned (`App::spawn_session`).
pub fn at_launch(record: &Record, p: &Policy) -> Result<(), String> {
    if record.id != p.record || record.path != p.folder {
        return Err("its clone changed since it was checked; press Enter to try again".into());
    }
    let resolved = std::fs::canonicalize(&record.path).ok();
    let found = crate::clone::observe(record).at_path;
    judge_clone(record, resolved.as_deref(), Some(&found), dot_git(record))?;
    if !temp::still_private(&p.temp_root, &p.temp) {
        return Err(
            "its temporary folder changed since it was checked; press Enter to try again".into()
        );
    }
    Ok(())
}

/// Looks at and makes ready what the session needs of the machine, for `judge_machine`: its
/// temporary folders first, the CLI, the programs, git's probe, the drives, the settings files,
/// the CLI's own file, and where every path the environment, the settings and the project name
/// leads. Called with the session's claim held, as it makes the session's temporary folder.
pub fn look_machine(s: &Snapshot) -> MachineLook {
    let places = s.write.places();
    let temp = temp::ready_root(&places.state, &places.parent).and_then(|root| {
        let kept = s.record.as_ref().and_then(|r| r.temp.as_deref());
        temp::session(&root, kept, s.fresh).map(|name| (root, name))
    });
    let shared = temp::ready_shared(&temp::shared(&places.env, uid(), &places.parent));
    let writable = s.write.look();
    let path = var(&s.env, "PATH").unwrap_or_default();
    let claude = find_cli(&s.program, &path, &writable);
    let version = (claude.as_ref().ok()).and_then(|c| {
        version(c, &s.env, &super::path_apart(&path, &writable).ok()?, &places.state)
    });
    let programs = Programs::find_apart(&path, &writable);
    let socat = super::resolve_apart("socat", &path, &writable)
        .and_then(|p| p.ok_or_else(|| "socat isn't installed".to_string()));
    let exe = std::fs::canonicalize(&s.exe).ok();
    let probe = programs.as_ref().is_ok_and(|p| probe(&p.git, &places.state));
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
    let claude_json = (s.claude_json.iter())
        .map(|f| settings::read_capped(f, settings::CLAUDE_JSON_MOST))
        .collect();
    let readable: Vec<PathBuf> =
        s.readable.iter().filter_map(|t| super::readable(t, &s.home, &s.repo).ok()).collect();
    let mut paths: Vec<PathBuf> = env::named(&s.env);
    paths.extend(settings::named(&files));
    paths.extend(readable);
    paths.extend([s.home.clone(), s.repo.clone()]);
    paths.extend(s.own.iter().cloned());
    paths.extend(s.clones.iter().cloned());
    paths.extend(s.others.iter().cloned());
    paths.push(s.claude_home.clone());
    paths.extend(writable.iter().cloned());
    let temps = places.folders();
    paths.extend(temps.iter().cloned());
    paths.extend(socket_places(&s.env, s.tmux.as_deref(), uid()));
    MachineLook {
        temp,
        shared,
        claude,
        version,
        writable,
        programs,
        socat,
        exe,
        probe,
        drives: super::drives(),
        settings: files,
        drop_ins: policies.map(|_| ()),
        claude_json,
        author,
        temps,
        seen: Seen::look(paths.iter().map(PathBuf::as_path)),
    }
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
/// of the environment but the probe's.
fn probe(git: &Path, dir: &Path) -> bool {
    let mut cmd = std::process::Command::new(git);
    cmd.env_clear().envs(env::probe_env()).env("GIT_CONFIG_NOSYSTEM", "1");
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").current_dir(dir);
    cmd.args(["config", "--get", env::PROBE.0]);
    crate::proc::run(&mut cmd, GIT_LIMIT).is_ok_and(|out| env::honours(&out.stdout))
}

/// Steps 3 to 8, in order: the temporary folders, the machine, the user's and managed settings,
/// "Also readable", then the policy.
pub fn judge_machine(s: &Snapshot, look: &MachineLook) -> Result<Policy, String> {
    let record = s.record.as_ref().ok_or("it has no clone yet")?;
    // 3. The temporary folders.
    let (temp_root, temp) = look.temp.clone()?;
    look.shared.clone()?;
    // 4. The machine: the CLI, the programs, the environment, git's pins and the drives.
    let claude = look.claude.clone()?;
    cli(s.cli, look.version.as_deref())?;
    let writable = Writable(&look.writable);
    let programs = look.programs.clone()?;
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
    // one the session can write, would have it read other files than the ones checked here.
    for name in ["HOME", "CLAUDE_CONFIG_DIR"] {
        let Some(value) = var(&s.env, name) else { continue };
        let at = Path::new(&value);
        let why = if !at.is_absolute() {
            "isn't a full path, so taskman can't tell which settings Claude Code would read"
        } else if inside(at) {
            "is in a folder a sandboxed session can write, so the session could change the \
             settings Claude Code reads"
        } else {
            continue;
        };
        return Err(format!(
            "{name} {why}; change it where taskman starts, or turn Sandbox off for this project"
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
    if !look.probe {
        return Err(format!(
            "{} doesn't take settings from its environment (GIT_CONFIG_COUNT, git 2.31 or later), \
             which keeps the CLI's own git from running the clone's programs: install a newer git",
            crate::untrusted::path(&programs.git)
        ));
    }
    changes.extend(env::git_pins(&s.env)?);
    let drives = look.drives.clone()?;
    // 5. The user's and managed settings, and the CLI's own file.
    look.drop_ins.clone()?;
    if let Some(why) = settings::refusal(&look.settings, &look.seen, &writable) {
        return Err(why);
    }
    let clone = [record.path.as_path(), record.real.as_path()];
    for (file, text) in s.claude_json.iter().zip(&look.claude_json) {
        if let Some(why) = settings::claude_json_refusal(file, text, &clone) {
            return Err(why);
        }
    }
    // 6. "Also readable", judged in full.
    let own = [&s.own[..], &look.temps[..]].concat();
    let kept = readable::Kept {
        home: &s.home,
        own: &own,
        repos: &[&[s.repo.clone()][..], &s.others[..], &s.clones[..]].concat(),
        drives: &drives,
    };
    let mut reads = Vec::new();
    for text in &s.readable {
        let path =
            super::readable(text, &s.home, &s.repo).map_err(|e| format!("Also readable: {e}"))?;
        reads.extend(readable::judge(&path, &look.seen, &kept)?);
    }
    // 7. The policy: the checkout's denial, the hosts and what's held.
    let checkout = denial(&s.repo, &look.seen)?;
    let hosts = (s.hosts.iter())
        .map(|h| super::host(h).map_err(|e| format!("Also reachable: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let held = held(&s.accounts, &s.env, &look.settings);
    let plugins = settings::plugins(&look.settings);
    // 8. What its hooks are told, on their command line, comes from these.
    let shared = temp::shared(&s.write.places().env, uid(), &s.write.places().parent);
    // The settings name these as they are: one they can't hold would be left out, and the
    // folder it hides read, or the clone not opened.
    for p in shared.iter().chain([&record.path, &record.real]) {
        if super::plain(p).is_none() {
            return Err(unheld(p));
        }
    }
    let hidden = hidden(s, look, record, &temp_root, &drives, &reads)?;
    let exe = look.exe.clone().ok_or("taskman couldn't find its own program")?;
    let base: Vec<(OsString, OsString)> = (s.env.iter())
        .filter(|(k, _)| !k.as_encoded_bytes().starts_with(b"TASKMAN_"))
        .cloned()
        .collect();
    let cage = super::cage::CageInputs {
        taskman: exe,
        bwrap: programs.bwrap.clone(),
        home: s.home.clone(),
        places: super::cage::Places {
            root: crate::clone::own_folder(&s.write.places().state, &record.id),
        },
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
        checkout,
        hidden,
        temp_root,
        temp,
        shared,
        claude,
        programs,
        socat,
        base,
        env: changes,
        readable: reads,
        hosts,
        held,
        plugins,
        cage,
    })
}

/// What the session's commands don't read besides its checkout and the shared temporary folders:
/// the home folder, as written and resolved; the drives; the CLIs' own folders and taskman's, the
/// project's other worktrees and every other clone, wherever they are; and each of the user's
/// socket places that's there (`socket_places`) but for one of `SOCKET_TOPS`, or one that holds
/// the clone or a readable folder, which the sandbox can't open again inside a socket place. One
/// of these that holds the session's own temporary folders refuses the start, as hiding it would
/// hide them and leaving it out would open the rest of it. Each must be a path the sandbox's
/// settings can hold.
fn hidden(
    s: &Snapshot,
    look: &MachineLook,
    record: &crate::clone::Record,
    root: &Path,
    drives: &[PathBuf],
    reads: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let mut out = vec![s.home.clone()];
    out.extend(look.seen.real(&s.home).filter(|r| *r != s.home).map(Path::to_path_buf));
    out.extend(drives.iter().cloned());
    // What the session is given, which a socket place that holds it is left open for. Not the
    // shared temporary folders: the session doesn't write them, and they're hidden anyway.
    let given: Vec<&Path> = [record.path.as_path(), record.real.as_path()]
        .into_iter()
        .chain(reads.iter().map(PathBuf::as_path))
        .collect();
    let holds_root = |at: &Path| {
        format!(
            "{} holds the temporary folders taskman gives sandboxed sessions ({}), so it can't be \
             hidden from them: move it, or turn Sandbox off for this project",
            crate::untrusted::path(at),
            crate::untrusted::path(root)
        )
    };
    // The CLIs' own folders and taskman's (its state, config and tokens), wherever they are, and
    // the project's other work: its worktrees and every other clone. Each as written and resolved,
    // unless the home folder hides it already; the clone and readable folders are opened inside
    // them as they are inside the home folder. A CLI's or taskman's own that isn't there yet is
    // hidden by its path, as the CLI makes its folder when it starts.
    let home: Vec<PathBuf> = out.clone();
    let mine = [record.path.as_path(), record.real.as_path()];
    let own: Vec<&PathBuf> = s.own.iter().chain([&s.claude_home]).collect();
    let others = own.iter().copied().chain(&s.others).chain(&s.clones);
    for p in others.filter(|p| !mine.contains(&p.as_path())) {
        let forms = match look.seen.real(p) {
            Some(real) => vec![p.as_path(), real],
            None if own.contains(&p) => vec![p.as_path()],
            None => continue,
        };
        for at in forms {
            if home.iter().any(|h| at.starts_with(h)) || out.iter().any(|o| o == at) {
                continue;
            }
            if root.starts_with(at) {
                return Err(holds_root(at));
            }
            out.push(at.to_path_buf());
        }
    }
    for place in socket_places(&s.env, s.tmux.as_deref(), uid()) {
        let there = look.seen.real(&place).is_some();
        if !there || SOCKET_TOPS.iter().any(|t| Path::new(t) == place) {
            continue;
        }
        if root.starts_with(&place) {
            return Err(holds_root(&place));
        }
        if !given.iter().any(|g| g.starts_with(&place)) {
            out.push(place);
        }
    }
    if let Some(p) = out.iter().find(|p| super::plain(p).is_none()) {
        return Err(unheld(p));
    }
    out.dedup();
    Ok(out)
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

/// The top folders a socket place never is: hiding one would hide the rest with it.
const SOCKET_TOPS: [&str; 5] = ["/", "/tmp", "/run", "/var/run", "/var/tmp"];

/// Where the user's unix sockets are, from the environment `env` taskman starts in and user id
/// `uid`: tmux's folder in /tmp and in `TMUX_TMPDIR`; the folder of the socket `TMUX` names (the
/// background service's tmux server's, when taskman runs in it), `tmux`, which the session's own
/// environment doesn't have; the runtime folder (`XDG_RUNTIME_DIR`: the user bus, gpg's agent, a
/// rootless docker), where it is by default, and the user bus's folder
/// (`DBUS_SESSION_BUS_ADDRESS`); an ssh agent's; X's and
/// ICE's; and docker's socket. A socket right in one of `SOCKET_TOPS` is named itself. Hidden
/// from the session's commands besides the sandbox's own refusal to make a unix socket
/// (`allowAllUnixSockets`), as one of these runs commands outside the sandbox (`tmux
/// new-window`, `systemd-run --user`).
pub fn socket_places(env: &[(OsString, OsString)], tmux: Option<&OsStr>, uid: u32) -> Vec<PathBuf> {
    let var = |name: &str| var(env, name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let place = |socket: &Path| match socket.parent() {
        Some(p) if !SOCKET_TOPS.iter().any(|t| Path::new(t) == p) => p.to_path_buf(),
        _ => socket.to_path_buf(),
    };
    let mut out = vec![PathBuf::from(format!("/tmp/tmux-{uid}"))];
    out.extend(var("TMUX_TMPDIR").map(|d| d.join(format!("tmux-{uid}"))));
    let tmux = tmux.and_then(OsStr::to_str).and_then(|t| t.rsplitn(3, ',').nth(2));
    let tmux = tmux.filter(|t| !t.is_empty()).map(PathBuf::from);
    out.extend(tmux.as_deref().map(place));
    out.extend(var("XDG_RUNTIME_DIR"));
    // Where it is by default too: an ssh or su login without pam_systemd doesn't say.
    out.push(PathBuf::from(format!("/run/user/{uid}")));
    let bus = var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
    for address in bus.to_str().unwrap_or_default().split(';') {
        let Some(keys) = address.strip_prefix("unix:") else { continue };
        let path = keys.split(',').find_map(|k| k.strip_prefix("path="));
        out.extend(path.map(|p| place(Path::new(p))));
    }
    out.extend(var("SSH_AUTH_SOCK").as_deref().map(place));
    out.extend(
        ["/tmp/.X11-unix", "/tmp/.ICE-unix", "/run/docker.sock", "/var/run/docker.sock"]
            .map(PathBuf::from),
    );
    out.retain(|p| p.is_absolute());
    out.dedup();
    out
}

/// Step 4's check of the CLI: Claude Code, at least `CLAUDE_FLOOR`, answering its version.
fn cli(cli: Cli, version: Option<&str>) -> Result<(), String> {
    if cli != Cli::Claude {
        return Err(format!("sandboxed sessions run Claude Code, not {}", cli.label()));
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

/// The checkout's denial: the project's folder as written and where it leads, each one the
/// sandbox's settings can hold (no pattern character).
fn denial(repo: &Path, seen: &Seen) -> Result<Vec<PathBuf>, String> {
    let mut out = vec![repo.to_path_buf()];
    out.extend(seen.real(repo).filter(|r| *r != repo).map(Path::to_path_buf));
    for p in &out {
        let plain = p.to_str().is_some_and(|t| !t.contains(super::PATTERN));
        if !plain {
            return Err(format!(
                "the project's folder, {}, has a character the sandbox's settings can't hold \
                 (* ? [ ] {{ }} \\ or a line break), so it can't be hidden from the session: \
                 move or rename it",
                crate::untrusted::path(p)
            ));
        }
    }
    Ok(out)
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
mod tests;
