//! The cage a sandboxed session's CLI runs in: taskman's own bubblewrap jail, built as an
//! allow-list, so what isn't put in it doesn't exist for the CLI or for anything it starts. It
//! holds the clone, the system read-only, the programs, a home of the clone's own at the real home
//! path, the config folder (`config_layout`), the clone's outbox and caches, and the folders the
//! project lets sessions read. The terminal is passed in as it is, and a seccomp filter
//! (`jail::cli_filter`) keeps anything in the cage from typing into it.
//!
//! The config folder is the user's real one, bound read-write so a token refresh can replace
//! `.credentials.json` by rename, which every other session sharing the login then sees. Every
//! other entry there at the start is covered: read-only, a folder of the clone's own, or hidden.
//! An entry that isn't there at the start gets nothing, so one the CLI makes lands in the real
//! folder: keeping the CLI from making one where it would matter is left to its own deny rules.
//!
//! portable-pty closes every descriptor but the standard three before it starts a session, so the
//! filter can't be handed to bubblewrap from the TUI: the session starts `taskman sandbox-exec`
//! (`exec`), which makes it and starts bubblewrap with it.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};

/// The config folder's entries the cage shows read-only, when they're there: the user's own
/// settings, instructions, agents, commands, skills and styles, which the CLI reads and a session
/// mustn't change. Not `plugins/`, whose MCP servers and hooks would run in the session.
pub const READ_ONLY: [&str; 8] = [
    "settings.json",
    "CLAUDE.md",
    "keybindings.json",
    "agents",
    "commands",
    "skills",
    "rules",
    "output-styles",
];

/// The config folder's entries the CLI writes, each given a copy of the clone's own
/// (`Places::config`) when it's there, so nothing the session writes reaches the user's own.
pub const WRITABLE: [&str; 14] = [
    // The transcripts, which resume and taskman's reader of session ids need.
    "projects",
    // The CLI's own session state.
    "sessions",
    "session-env",
    // Bash's snapshot of the shell, the clone's own so no session on the host ever sources it.
    "shell-snapshots",
    // Checkpoints.
    "file-history",
    // The task list.
    "todos",
    "plans",
    // Prompt history.
    HISTORY,
    // The clone's own, so a restore can't reach the user's files.
    "backups",
    // The CLI's own working files.
    "cache",
    "paste-cache",
    "debug",
    "state",
    "telemetry",
];

/// The one writable entry that's a file; the others are folders.
const HISTORY: &str = "history.jsonl";

/// The login, left live: a token refresh in the cage rotates the one login that the host and the
/// other sessions share, as a copy would log them out.
const CREDENTIALS: &str = ".credentials.json";

/// The CLI's own state file, which is given the seeded copy (`prepare`).
const CLAUDE_JSON: &str = ".claude.json";

/// The keys of the user's `.claude.json` the seeded copy keeps: the account and the onboarding
/// already done, so the CLI starts logged in, without its first-run screens. Not the folders'
/// entries (`projects`), which hold other folders' MCP servers and history, nor `mcpServers`.
const ACCOUNT_KEYS: [&str; 10] = [
    "oauthAccount",
    "userID",
    "hasCompletedOnboarding",
    "lastOnboardingVersion",
    "firstStartTime",
    "machineID",
    "trainingConsentSettledAt",
    "groveChoiceSeenAt",
    "migrationVersion",
    "installMethod",
];

/// Toolchain folders under the home folder the cage shows read-only, when they're there. Not
/// `~/.cargo` or `~/.npmrc` themselves, which hold registry tokens.
const HOME_TOOLCHAINS: [&str; 4] = [".cargo/bin", ".rustup", ".nvm/versions", "go/bin"];

/// Toolchain folders elsewhere the cage shows read-only, when they're there.
const TOOLCHAINS: [&str; 4] = ["/opt", "/nix/store", "/snap", "/home/linuxbrew/.linuxbrew"];

/// The size of the cage's `/tmp`, a tmpfs of its own.
const TMP_SIZE: &str = "1073741824";

/// The folders `PATH` ends with in the cage.
const SYSTEM_PATH: &str = "/usr/bin:/bin";

/// The host's proxies, passed on when they hold no credentials.
const PROXIES: [&str; 3] = ["HTTPS_PROXY", "HTTP_PROXY", "NO_PROXY"];

/// A mount of the cage's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mount {
    /// `from` shown at `to`, writable.
    Bind { from: PathBuf, to: PathBuf },
    /// `from` shown at `to`, read-only.
    ReadOnly { from: PathBuf, to: PathBuf },
    /// An empty read-only folder over `at`.
    Empty { at: PathBuf },
}

/// The config folder `cfg` in the cage, as its entries are now: the folder itself bound
/// read-write, then over each entry
/// - `.credentials.json`: nothing, so it's live; it must be a plain file;
/// - `.claude.json`: the seeded copy at `seeded_claude_json`;
/// - one of `READ_ONLY`: itself, read-only, by a descriptor `sandbox-exec` opens (`pin_entries`);
///   only a file or a folder;
/// - one of `WRITABLE`: the clone's own copy, in `per_clone_config`;
/// - any other folder: an empty read-only one;
/// - any other file: `/dev/null`, read-only.
///
/// An entry that isn't there gets nothing. Nor is a link followed: any session can write the
/// folder, so one there may be a session's, made to have a later start show some other folder of
/// the host's. One the user had when Sandbox was turned on (`links`, each name and what it says)
/// is taken: the mount goes where it leads in the cage, and from what it leads to on the host,
/// which mustn't be in the folder itself. Any other link refuses the start. This is the one place
/// that decides the config folder's mounts: anything made in the folder before it's called is
/// covered like the rest.
pub fn config_layout(
    cfg: &Path,
    per_clone_config: &Path,
    seeded_claude_json: &Path,
    links: &[(OsString, PathBuf)],
) -> Result<Vec<Mount>, String> {
    let shown = crate::untrusted::path;
    let listed = |e: io::Error| format!("couldn't list Claude Code's folder, {}: {e}", shown(cfg));
    let mut names = std::fs::read_dir(cfg)
        .map_err(listed)?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<io::Result<Vec<OsString>>>()
        .map_err(listed)?;
    names.sort();
    let mut out = vec![Mount::Bind { from: cfg.to_path_buf(), to: cfg.to_path_buf() }];
    for name in names {
        let at = cfg.join(&name);
        let meta = match std::fs::symlink_metadata(&at) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("couldn't look at {}: {e}", shown(&at))),
        };
        // Left live: the login, which every session of the user's rewrites as its token is
        // refreshed. A link there, which a session could make, would have them write it where
        // the link leads, out of the sandbox's sight.
        if name == CREDENTIALS {
            if !meta.is_file() {
                return Err(format!(
                    "{} isn't a plain file, as Claude Code writes it: a sandboxed session could \
                     have made it a link, which your other sessions would write your login \
                     through. Remove it and run /login in Claude Code, or turn Sandbox off for \
                     this project",
                    shown(&at)
                ));
            }
            continue;
        }
        // Where the mount goes in the cage, and what it shows from the host.
        let (to, from, kind) = if meta.file_type().is_symlink() {
            let said = std::fs::read_link(&at).unwrap_or_default();
            // Its name or what it says isn't text, which the project's state can't hold.
            if name.to_str().is_none() || said.to_str().is_none() {
                return Err(format!(
                    "{} is a link whose name or target isn't text, so taskman can't keep it as \
                     yours: rename it, or replace it with what it leads to",
                    shown(&at)
                ));
            }
            if !links.iter().any(|(n, t)| *n == name && *t == said) {
                return Err(format!(
                    "{} is a link that wasn't there, or said something else, when Sandbox was \
                     turned on, which a sandboxed session could have made to show another of your \
                     folders to the next one, so taskman doesn't follow it: if it's yours, turn \
                     Sandbox off and on again for this project to keep it, or replace it with what \
                     it leads to",
                    shown(&at)
                ));
            }
            // The user's, which leads nowhere now: where it leads in the cage, a session could
            // make what the next start's CLI reads through it, out of the deny rules' reach.
            let real = std::fs::canonicalize(&at).map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => format!(
                    "{} leads to {}, which doesn't exist: create it, or remove the link",
                    shown(&at),
                    shown(&said)
                ),
                _ => format!("couldn't tell where {} leads: {e}", shown(&at)),
            })?;
            let real_cfg = std::fs::canonicalize(cfg).unwrap_or_else(|_| cfg.to_path_buf());
            if real.starts_with(&real_cfg) || real.starts_with(cfg) {
                return Err(format!(
                    "{} leads into Claude Code's folder, which sandboxed sessions can write: \
                     replace it with what it leads to, or turn Sandbox off for this project",
                    shown(&at)
                ));
            }
            let kind = std::fs::metadata(&real)
                .map_err(|e| format!("couldn't look at {}: {e}", shown(&real)))?
                .file_type();
            (lexical(&cfg.join(&said)), real.clone(), kind)
        } else {
            (at.clone(), at, meta.file_type())
        };
        let is_dir = kind.is_dir();
        let mount = match name.to_str() {
            Some(CLAUDE_JSON) => Mount::Bind { from: seeded_claude_json.to_path_buf(), to },
            // Shown as it is, so only a file or a folder: a pipe or a socket a session made there
            // would stop the next one's CLI as it reads it.
            Some(n) if READ_ONLY.contains(&n) && !(kind.is_file() || is_dir) => {
                return Err(not_plain(&from));
            }
            Some(n) if READ_ONLY.contains(&n) => Mount::ReadOnly { from, to },
            Some(n) if WRITABLE.contains(&n) => Mount::Bind { from: per_clone_config.join(n), to },
            _ if is_dir => Mount::Empty { at: to },
            _ => Mount::ReadOnly { from: "/dev/null".into(), to },
        };
        out.push(mount);
    }
    Ok(out)
}

/// Why `at`, an entry shown in the cage, refuses the start: it's neither a file nor a folder.
fn not_plain(at: &Path) -> String {
    format!(
        "{} is neither a file nor a folder, which a sandboxed session could have made to stop the \
         next one: remove it, or turn Sandbox off for this project",
        crate::untrusted::path(at)
    )
}

/// `p` with each `.` left out and each `..` taking off the part before it, as written: where a
/// link that says `p` leads in the cage, whose folders are the host's paths.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in p.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// A clone's own folders for its cage, under `<state>/clones/<id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    pub root: PathBuf,
}

impl Places {
    /// The cage's home, shown at the real home path.
    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// The clone's own copies of the config folder's `WRITABLE` entries.
    pub fn config(&self) -> PathBuf {
        self.root.join("config")
    }

    /// The package caches.
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Where the session's hooks and status line write for the TUI.
    pub fn outbox(&self) -> PathBuf {
        self.root.join("outbox")
    }

    /// The seeded `.claude.json`: in the home, where the CLI reads it without `CLAUDE_CONFIG_DIR`;
    /// shown over the config folder's own with it (`config_layout`).
    pub fn claude_json(&self) -> PathBuf {
        self.home().join(CLAUDE_JSON)
    }

    /// git's configuration in the cage, read-only.
    pub fn gitconfig(&self) -> PathBuf {
        self.home().join(".gitconfig")
    }
}

/// Makes `places`' folders, each the user's alone (0700), and the clone's own copy of each
/// writable entry (an empty `history.jsonl`), keeping what's in them from the clone's last start;
/// and writes, afresh, the seeded `.claude.json` (from the user's, at `host_claude_json`, which
/// may not be there) for the clone at `clone`, and a `.gitconfig` naming the author `name` and
/// `email`, each left out when empty. Before the cage starts, so a folder that can't be made fails
/// the start. The home's files are replaced by rename, never written through a link the last
/// session left there.
pub fn prepare(
    places: &Places,
    clone: &Path,
    host_claude_json: &Path,
    name: &str,
    email: &str,
) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let made = |p: &Path, e: io::Error| format!("couldn't make {}: {e}", crate::store::tilde(p));
    if let Some(parent) = places.root.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| made(parent, e))?;
    }
    let mut folders = vec![places.root.clone(), places.home(), places.config()];
    folders.extend(WRITABLE.iter().filter(|n| **n != HISTORY).map(|n| places.config().join(n)));
    folders.extend([places.cache(), places.outbox()]);
    for dir in &folders {
        own_folder(dir).map_err(|e| made(dir, e))?;
    }
    let history = places.config().join(HISTORY);
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&history)
        .map_err(|e| made(&history, e))?;
    if !file.metadata().map_err(|e| made(&history, e))?.is_file() {
        return Err(format!("{} isn't a file", crate::store::tilde(&history)));
    }
    let text = super::settings::read_capped(host_claude_json, super::settings::CLAUDE_JSON_MOST)
        .map_err(|why| format!("{} can't be read: {why}", crate::store::tilde(host_claude_json)))?;
    let seeded = seeded_claude_json(text.as_deref(), clone)
        .map_err(|why| format!("{} can't be read: {why}", crate::store::tilde(host_claude_json)))?;
    replace(&places.claude_json(), seeded.as_bytes())
        .map_err(|e| made(&places.claude_json(), e))?;
    replace(&places.gitconfig(), gitconfig(name, email)?.as_bytes())
        .map_err(|e| made(&places.gitconfig(), e))
}

/// Makes folder `dir` if it isn't there, and leaves it the user's alone (0700). Err when it's
/// there as anything but a folder, a link among them.
fn own_folder(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::other("it's there, and isn't a folder"));
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Puts `bytes` at `path` as a new file of the user's alone (0600), renamed over whatever was
/// there, so a link left at `path` is replaced, never followed.
fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let name = path.file_name().ok_or_else(|| io::Error::other("no file name"))?;
    let mut tmp_name = name.to_os_string();
    tmp_name.push(format!(".{}.tmp", crate::util::random_hex()?));
    let tmp = path.with_file_name(tmp_name);
    let written = (|| {
        let mut f =
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// The seeded `.claude.json` for the clone at `clone`, from the user's own `host` (None when
/// there's none): the account keys (`ACCOUNT_KEYS`), onboarding done, the clone's folder trusted
/// and no other folder's entry, no MCP servers, and no updates. Err when the user's isn't a JSON
/// object.
fn seeded_claude_json(host: Option<&str>, clone: &Path) -> Result<String, String> {
    use serde_json::{Map, Value, json};
    let host = match host {
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(o)) => o,
            _ => return Err("it isn't a JSON object".into()),
        },
        None => Map::new(),
    };
    let mut out: Map<String, Value> =
        ACCOUNT_KEYS.iter().filter_map(|k| Some((k.to_string(), host.get(*k)?.clone()))).collect();
    out.insert("hasCompletedOnboarding".into(), Value::Bool(true));
    out.insert("autoUpdates".into(), Value::Bool(false));
    out.insert("autoConnectIde".into(), Value::Bool(false));
    out.insert("autoInstallIdeExtension".into(), Value::Bool(false));
    let clone = clone.to_str().ok_or("the clone's folder isn't UTF-8")?;
    out.insert(
        "projects".into(),
        json!({ clone: { "hasTrustDialogAccepted": true, "hasCompletedProjectOnboarding": true } }),
    );
    serde_json::to_string(&Value::Object(out)).map_err(|e| e.to_string())
}

/// A `.gitconfig` naming the author `name` and `email` and nothing else, each quoted as git reads
/// a value. Err for one with a line break or other control character, which no name has.
fn gitconfig(name: &str, email: &str) -> Result<String, String> {
    let quoted = |what: &str, v: &str| {
        if v.chars().any(char::is_control) {
            return Err(format!("the git {what} has a control character in it"));
        }
        Ok(format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"")))
    };
    // One the user hasn't set is left out, as git falls back from a missing one but refuses an
    // empty one.
    let mut lines = String::new();
    for (key, what, v) in [("name", "user name", name), ("email", "email", email)] {
        if !v.is_empty() {
            lines += &format!("\t{key} = {}\n", quoted(what, v)?);
        }
    }
    Ok(if lines.is_empty() { lines } else { format!("[user]\n{lines}") })
}

/// What the cage is made from: everything it shows, given, so `build` looks at nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CageInputs {
    /// taskman's own program, which runs `sandbox-exec` outside the cage.
    pub taskman: PathBuf,
    /// bubblewrap, by its absolute path (`jail::Programs`).
    pub bwrap: PathBuf,
    /// The real home folder, where the cage's home is shown.
    pub home: PathBuf,
    /// The clone's own folders, made by `prepare`.
    pub places: Places,
    /// The config folder, as the CLI finds it: `CLAUDE_CONFIG_DIR`, or `~/.claude`.
    pub cfg: PathBuf,
    /// The config folder's mounts (`config_layout`).
    pub config: Vec<Mount>,
    /// The clone, where the session works.
    pub clone: PathBuf,
    /// The programs shown read-only at their own paths: the CLI (or node and its package's
    /// folder) and taskman.
    pub programs: Vec<PathBuf>,
    /// The CLI's command line in the cage: its program, then its arguments.
    pub cli: Vec<OsString>,
    /// What's on this machine (`Look::here`).
    pub look: Look,
    /// The environment taskman runs in, which the cage's is picked from.
    pub env: Vec<(OsString, OsString)>,
}

/// What `build` needs to know of this machine, looked at before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Look {
    /// The system's folders (`jail::SYSTEM`) that are here: each a folder, or a link and what it
    /// says.
    pub system: Vec<(PathBuf, Option<PathBuf>)>,
    /// Where `/etc/resolv.conf` leads, when it's a link to a file outside `/etc` and `/usr`.
    pub resolver: Option<PathBuf>,
    /// The project's "Also readable" folders and the toolchain folders that are here.
    pub shown: Vec<PathBuf>,
}

impl Look {
    /// This machine as it is now, with folders `shown` as the preflight judged them: the
    /// toolchain folders (`readable::toolchain`) and "Also readable" (`readable::judge`).
    pub fn here(shown: &[PathBuf]) -> Look {
        let system = crate::jail::SYSTEM
            .iter()
            .map(Path::new)
            .filter_map(|p| {
                let m = std::fs::symlink_metadata(p).ok()?;
                if m.file_type().is_symlink() {
                    Some((p.to_path_buf(), Some(std::fs::read_link(p).ok()?)))
                } else {
                    m.is_dir().then(|| (p.to_path_buf(), None))
                }
            })
            .collect();
        let conf = Path::new("/etc/resolv.conf");
        let linked = std::fs::symlink_metadata(conf).is_ok_and(|m| m.file_type().is_symlink());
        let resolver = std::fs::canonicalize(conf)
            .ok()
            .filter(|r| linked && r.is_file() && !r.starts_with("/etc") && !r.starts_with("/usr"));
        let mut folders: Vec<PathBuf> = Vec::new();
        for p in shown {
            if p.is_dir() && !folders.contains(p) {
                folders.push(p.clone());
            }
        }
        Look { system, resolver, shown: folders }
    }
}

/// The toolchain folders the cage shows when they're there and the preflight passes them
/// (`readable::toolchain`), for home folder `home`.
pub fn toolchains(home: &Path) -> Vec<PathBuf> {
    let in_home = HOME_TOOLCHAINS.iter().map(|t| home.join(t));
    in_home.chain(TOOLCHAINS.iter().map(PathBuf::from)).collect()
}

/// Every path the cage mounts something at, as `build` gives them to bubblewrap: the shown
/// folders, the config folder and its entries, the clone's own folders, the clone, the programs
/// and the home's files.
pub fn destinations(i: &CageInputs) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = i.look.shown.clone();
    out.push(i.cfg.clone());
    out.extend(i.config.iter().map(|m| match m {
        Mount::Bind { to, .. } | Mount::ReadOnly { to, .. } => to.clone(),
        Mount::Empty { at } => at.clone(),
    }));
    out.extend([i.places.outbox(), i.places.cache(), i.clone.clone()]);
    out.extend(i.programs.iter().cloned());
    out.extend([i.home.join(".gitconfig"), i.home.join(CLAUDE_JSON)]);
    out
}

/// Takes away each link on the way to a mount's destination under the home `home`, in the clone's
/// own home `own_home`, which is shown at `home` and which the last session could write: bubblewrap
/// makes a missing destination where the path leads, and a link there, aimed through its old root,
/// would have it make folders on the host. Each link goes, never what it leads to; bubblewrap then
/// makes the folders afresh in the clone's home. Before the cage starts, while no session of the
/// clone's runs.
pub fn unlink_on_the_way(home: &Path, own_home: &Path, dests: &[PathBuf]) -> Result<(), String> {
    for dest in dests {
        let Ok(rel) = dest.strip_prefix(home) else { continue };
        let mut at = own_home.to_path_buf();
        for part in rel.components() {
            at.push(part);
            match std::fs::symlink_metadata(&at) {
                Ok(m) if m.file_type().is_symlink() => {
                    std::fs::remove_file(&at).map_err(|e| {
                        format!("couldn't take away a link at {}: {e}", crate::untrusted::path(&at))
                    })?;
                    break;
                }
                Ok(m) if m.is_dir() => {}
                // A file, or nothing: bubblewrap makes the rest, or fails the start on a file.
                _ => break,
            }
        }
    }
    Ok(())
}

/// A session's start in its cage: `program` with `args` and only `env`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cage {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

/// The cage for `inputs`: taskman's `sandbox-exec`, starting bubblewrap with the cage's mounts,
/// then the CLI in it, with the environment's allow-list. In order, each over what's before:
/// - the system read-only (`/usr` and its links, `/etc`, the resolver file's target), a new
///   `/proc` and `/dev` (with `/dev/shm` empty and read-only), and a `/tmp` of its own of 1 GiB;
/// - the clone's home at the real home path, its `.gitconfig` read-only;
/// - the "Also readable" and toolchain folders, read-only;
/// - the config folder (`config_layout`), the outbox, the cache and the clone, read-write, over
///   any folder shown before;
/// - the programs, read-only, last, so no folder shown hides them;
/// - each empty folder made read-only, after anything mounted in it.
///
/// It starts in the clone. Err when a path isn't absolute, the clone and the clone's own folders
/// overlap, a folder shown holds what the cage keeps apart, or a proxy setting holds credentials.
pub fn build(inputs: &CageInputs) -> Result<Cage, String> {
    let i = inputs;
    let root = &i.places.root;
    let paths = [&i.taskman, &i.bwrap, &i.home, &i.cfg, &i.clone, root];
    if let Some(p) =
        paths.into_iter().chain(&i.programs).chain(&i.look.shown).find(|p| !plain_absolute(p))
    {
        return Err(format!(
            "{} isn't an absolute path without .., which the sandbox needs",
            crate::untrusted::path(p)
        ));
    }
    let Some(cli) = i.cli.first() else { return Err("there's no CLI to start".into()) };
    // The program it starts is one shown read-only where it is, as the preflight judged it:
    // never one found on the cage's PATH.
    if !i.programs.iter().any(|p| p.as_os_str() == cli) {
        return Err(format!(
            "{} isn't among the programs the sandbox shows, so it can't be what starts there",
            crate::untrusted::path(Path::new(cli))
        ));
    }
    if i.clone.starts_with(root) || root.starts_with(&i.clone) {
        return Err(format!(
            "the clone {} and its sandbox's own folders overlap",
            crate::untrusted::path(&i.clone)
        ));
    }
    let kept = [&i.clone, root, &i.cfg, &i.home];
    if let Some(s) = i.look.shown.iter().find(|s| kept.iter().any(|k| k.starts_with(s))) {
        return Err(format!(
            "{} holds your home folder, the config folder or the clone, which the sandbox keeps \
             apart: take it out of Also readable, or turn Sandbox off for this project",
            crate::untrusted::path(s)
        ));
    }
    let env = environment(i)?;

    let mut b: Vec<OsString> = Vec::new();
    let mut add = |words: &[&OsStr]| b.extend(words.iter().map(|w| w.to_os_string()));
    for w in ["--unshare-all", "--share-net", "--die-with-parent"] {
        add(&[w.as_ref()]);
    }
    for (p, link) in &i.look.system {
        match link {
            Some(to) => add(&["--symlink".as_ref(), to.as_os_str(), p.as_os_str()]),
            None => add(&["--ro-bind".as_ref(), p.as_os_str(), p.as_os_str()]),
        }
    }
    add(&["--ro-bind".as_ref(), "/etc".as_ref(), "/etc".as_ref()]);
    if let Some(r) = &i.look.resolver {
        add(&["--ro-bind".as_ref(), r.as_os_str(), r.as_os_str()]);
    }
    add(&["--proc".as_ref(), "/proc".as_ref(), "--dev".as_ref(), "/dev".as_ref()]);
    // bubblewrap's /dev has a writable shm folder, with no bound on its size. Made read-only
    // last, with the other empty folders, as a folder shown may be in it.
    add(&["--tmpfs".as_ref(), "/dev/shm".as_ref()]);
    let mut empty: Vec<&Path> = vec![Path::new("/dev/shm")];
    add(&["--size".as_ref(), TMP_SIZE.as_ref(), "--tmpfs".as_ref(), "/tmp".as_ref()]);
    let home = i.places.home();
    add(&["--bind".as_ref(), home.as_os_str(), i.home.as_os_str()]);
    let gitconfig = i.home.join(".gitconfig");
    add(&["--ro-bind".as_ref(), i.places.gitconfig().as_os_str(), gitconfig.as_os_str()]);
    for s in &i.look.shown {
        add(&["--ro-bind".as_ref(), s.as_os_str(), s.as_os_str()]);
    }
    for m in &i.config {
        match m {
            Mount::Bind { from, to } => add(&["--bind".as_ref(), from.as_os_str(), to.as_os_str()]),
            // By a descriptor `sandbox-exec` opens as it starts the cage, never following a link
            // (`pin_entries`): the folder's writable, by other cages too, until then.
            // `/dev/null`, over a file hidden, is the system's: bound by its path.
            Mount::ReadOnly { from, to } if from == Path::new("/dev/null") => {
                add(&["--ro-bind".as_ref(), from.as_os_str(), to.as_os_str()]);
            }
            Mount::ReadOnly { from, to } => {
                add(&[PIN.as_ref(), from.as_os_str(), to.as_os_str()]);
            }
            Mount::Empty { at } => {
                add(&["--tmpfs".as_ref(), at.as_os_str()]);
                empty.push(at);
            }
        }
    }
    for p in [i.places.outbox(), i.places.cache(), i.clone.clone()] {
        add(&["--bind".as_ref(), p.as_os_str(), p.as_os_str()]);
    }
    for p in &i.programs {
        add(&["--ro-bind".as_ref(), p.as_os_str(), p.as_os_str()]);
    }
    for at in empty {
        add(&["--remount-ro".as_ref(), at.as_os_str()]);
    }
    add(&["--chdir".as_ref(), i.clone.as_os_str(), "--".as_ref(), cli.as_os_str()]);

    let mut args: Vec<OsString> = vec!["sandbox-exec".into(), "--".into(), i.bwrap.clone().into()];
    args.extend(b);
    args.extend(i.cli[1..].iter().cloned());
    Ok(Cage { program: i.taskman.clone(), args, env })
}

/// Whether `p` is absolute, with no `..` in it, which would lead out of what it names.
fn plain_absolute(p: &Path) -> bool {
    p.is_absolute() && !p.components().any(|c| c == Component::ParentDir)
}

/// The cage's environment, an allow-list: `PATH`, the host's toolchain folders on it in its own
/// order (those under a folder shown) and then the system's; who the user is and the terminal and
/// locale's settings, as the host has them; `/tmp`; the config folder, when the user names one;
/// the caches, the clone's own; updates and claude.ai's MCP servers off; git's pins
/// (`env::GIT_PINS`, `env::GIT_NO_LOCKS`); and the proxies, unless one holds credentials, which
/// is Err.
fn environment(i: &CageInputs) -> Result<Vec<(OsString, OsString)>, String> {
    let host = |k: &str| i.env.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let mut path: Vec<PathBuf> = Vec::new();
    for d in std::env::split_paths(&host("PATH").unwrap_or_default()) {
        if plain_absolute(&d) && i.look.shown.iter().any(|s| d.starts_with(s)) && !path.contains(&d)
        {
            path.push(d);
        }
    }
    let mut joined = std::env::join_paths(&path).map_err(|e| e.to_string())?;
    if !joined.is_empty() {
        joined.push(":");
    }
    joined.push(SYSTEM_PATH);
    let cache = i.places.cache();
    let mut env: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), joined),
        ("HOME".into(), i.home.clone().into()),
        ("SHELL".into(), "/bin/bash".into()),
        ("TERM".into(), host("TERM").filter(|t| !t.is_empty()).unwrap_or("xterm-256color".into())),
        ("LANG".into(), host("LANG").filter(|l| !l.is_empty()).unwrap_or("C.UTF-8".into())),
        ("TMPDIR".into(), "/tmp".into()),
        ("XDG_CACHE_HOME".into(), cache.clone().into()),
        ("CARGO_HOME".into(), cache.join("cargo").into()),
        ("npm_config_cache".into(), cache.join("npm").into()),
        ("GOMODCACHE".into(), cache.join("gomod").into()),
        ("GOCACHE".into(), cache.join("go").into()),
        ("PIP_CACHE_DIR".into(), cache.join("pip").into()),
        ("DISABLE_AUTOUPDATER".into(), "1".into()),
        ("ENABLE_CLAUDEAI_MCP_SERVERS".into(), "false".into()),
        // No IDE: its extension's server is on the host, its token in a lock file in `ide/`,
        // and its tools run code there. Over `autoConnectIde`, which the seeded file sets too.
        ("CLAUDE_CODE_AUTO_CONNECT_IDE".into(), "false".into()),
        ("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL".into(), "1".into()),
    ];
    // git's configuration that runs a program on a read-only command, pinned for every git in
    // the cage: the CLI's own and the user's hooks' run outside Claude Code's sandbox, and read the
    // clone's git configuration, which the session writes. A settings file whose `env` would put
    // its own over them refuses the start (`env::overrides_pins`).
    env.push(("GIT_CONFIG_COUNT".into(), super::env::GIT_PINS.len().to_string().into()));
    for (n, (k, v)) in super::env::GIT_PINS.iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{n}").into(), (*k).into()));
        env.push((format!("GIT_CONFIG_VALUE_{n}").into(), (*v).into()));
    }
    let (k, v) = super::env::GIT_NO_LOCKS;
    env.push((k.into(), v.into()));
    for k in ["USER", "LOGNAME", "COLORTERM", "TZ"] {
        if let Some(v) = host(k) {
            env.push((k.into(), v));
        }
    }
    if host("CLAUDE_CONFIG_DIR").is_some_and(|v| !v.is_empty()) {
        env.push(("CLAUDE_CONFIG_DIR".into(), i.cfg.clone().into()));
    }
    for k in PROXIES {
        if let Some(v) = host(k) {
            if v.as_encoded_bytes().contains(&b'@') {
                return Err(format!(
                    "{k} holds a user name or password, which a sandboxed session would be given: \
                     use a proxy without credentials in the URL, or turn Sandbox off for this \
                     project"
                ));
            }
            env.push((k.into(), v));
        }
    }
    let mut locale: Vec<(OsString, OsString)> = Vec::new();
    for (k, v) in &i.env {
        if k.as_encoded_bytes().starts_with(b"LC_") {
            locale.retain(|(n, _)| n != k);
            locale.push((k.clone(), v.clone()));
        }
    }
    env.extend(locale);
    Ok(env)
}

/// bubblewrap's option that binds a descriptor read-only, which `build` gives a path in place of
/// the descriptor for `sandbox-exec` to open (`pin_entries`).
const PIN: &str = "--ro-bind-fd";

/// `args` with each path `build` gave `--ro-bind-fd` opened, without following a link and left
/// open across the exec, and given by its descriptor, with the descriptors to keep until then.
/// Err when one can't be opened or is a link: a config entry made a link since the preflight
/// looked, by a session, which would have the cage show where it leads.
pub fn pin_entries(
    args: &[OsString],
) -> Result<(Vec<OsString>, Vec<std::os::fd::OwnedFd>), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let mut out = Vec::with_capacity(args.len());
    let mut fds = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        out.push(word.clone());
        // What follows bubblewrap's own `--` is the CLI's command line, never opened here.
        if word == "--" {
            out.extend(words.cloned());
            break;
        }
        if word != PIN {
            continue;
        }
        let Some(from) = words.next() else { break };
        if !from.is_empty() && from.as_bytes().iter().all(u8::is_ascii_digit) {
            out.push(from.clone());
            continue;
        }
        let shown = crate::untrusted::path(Path::new(from));
        // Not close-on-exec: bubblewrap takes it.
        let fd = crate::jail::open_at(None, from, libc::O_PATH | libc::O_NOFOLLOW)
            .map_err(|e| format!("couldn't open {shown}: {e}"))?;
        let meta = std::fs::File::from(fd.try_clone().map_err(|e| e.to_string())?)
            .metadata()
            .map_err(|e| format!("couldn't look at {shown}: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{shown} became a link since taskman checked it, which a sandboxed session could \
                 have made: replace it with what it leads to, and start the session again"
            ));
        }
        if !(meta.is_file() || meta.is_dir()) {
            return Err(not_plain(Path::new(from)));
        }
        out.push(fd.as_raw_fd().to_string().into());
        fds.push(fd);
    }
    Ok((out, fds))
}

/// `taskman sandbox-exec -- PROGRAM ARGS...`: starts PROGRAM (bubblewrap) with `--seccomp FD`
/// before ARGS, FD a pipe holding the CLI's seccomp filter (`jail::cli_filter`), and nothing else
/// open but the standard three. It reads nothing but its arguments: the environment is passed on
/// as it was given. Returns only when it can't start PROGRAM, with the exit status.
pub fn exec(args: &[OsString]) -> i32 {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let Some((program, rest)) =
        args.split_first().filter(|(dash, _)| *dash == "--").and_then(|(_, r)| r.split_first())
    else {
        eprintln!("taskman: usage: taskman sandbox-exec -- PROGRAM [ARGS...]");
        return 2;
    };
    let program = Path::new(program);
    if !program.is_absolute() {
        eprintln!("taskman: sandbox-exec takes the program by its absolute path");
        return 2;
    }
    // portable-pty closes the rest, and a session's start goes through it; this keeps anything
    // else out too.
    if let Err(e) = crate::jail::close_others_on_exec() {
        eprintln!("taskman: sandbox-exec couldn't close its descriptors: {e}");
        return 1;
    }
    let filter = crate::jail::cli_filter()
        .ok_or("taskman's sandbox doesn't run on this processor's architecture".to_string())
        .and_then(|f| crate::jail::filter_pipe(&f, false));
    let fd = match filter {
        Ok(fd) => fd,
        Err(e) => {
            eprintln!("taskman: {e}");
            return 1;
        }
    };
    let (rest, _pinned) = match pin_entries(rest) {
        Ok(pinned) => pinned,
        Err(e) => {
            eprintln!("taskman: {e}");
            return 1;
        }
    };
    let e = std::process::Command::new(program)
        .arg("--seccomp")
        .arg(fd.as_raw_fd().to_string())
        .args(rest)
        .exec();
    eprintln!("taskman: couldn't start {}: {e}", program.display());
    127
}

#[cfg(test)]
mod tests;
