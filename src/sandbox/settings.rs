//! The user's own and managed Claude settings, as a sandboxed session would get them
//! (docs/design.md, "Sandboxed sessions"): it starts with `--setting-sources user`, so the
//! project's own settings aren't loaded, but the user's and the managed ones are, and the CLI
//! merges their lists with what taskman gives it and lets managed settings win over it. A setting
//! there that would widen what the session reaches refuses the start, naming the setting and the
//! file; taskman never writes them. Pure: the files are read once by the preflight's thread
//! (`File`), and the checks here only read what was read.

use super::env::{self, Seen, Writable};
use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The machine's policy folder, which holds the managed settings file (`MANAGED`) and its drop-in
/// folder (`DROP_INS`): every session gets them, and they win over `--settings`.
pub const POLICY: &str = "/etc/claude-code";

/// A policy folder the CLI reads in place of `POLICY`, when it's set: both are read, so whichever
/// the CLI reads is judged.
pub const POLICY_VAR: &str = "CLAUDE_CODE_MANAGED_SETTINGS_PATH";

/// The managed MCP servers' file in a policy folder: servers given to every session, which a
/// sandboxed session can't take (S1).
pub const MANAGED_MCP: &str = "managed-mcp.json";

/// The managed settings file in a policy folder, and its drop-in folder: each `.json` file in it,
/// in name order.
pub const MANAGED: &str = "managed-settings.json";
pub const DROP_INS: &str = "managed-settings.d";

/// Claude Desktop's managed settings, which the CLI reads too (its own words: "Claude Desktop's
/// device profile holds … Claude Code settings").
pub const DESKTOP_MANAGED: &str = "/etc/claude-desktop/managed-settings.json";

/// A pinned setting's value (`PINNED`): a text one with the values besides it a managed file may
/// set, as they only narrow what the session does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pin {
    Bool(bool),
    Text(&'static str, &'static [&'static str]),
}

impl Pin {
    /// The value taskman sets, as the settings hold it.
    pub fn json(self) -> Value {
        match self {
            Pin::Bool(b) => Value::Bool(b),
            Pin::Text(t, _) => Value::String(t.into()),
        }
    }

    /// Whether a managed file's `value` holds the session in as the pin does.
    fn holds(self, value: &Value) -> bool {
        match self {
            Pin::Bool(b) => value.as_bool() == Some(b),
            Pin::Text(t, also) => value.as_str().is_some_and(|v| v == t || also.contains(&v)),
        }
    }
}

use Pin::{Bool, Text};

/// Settings taskman gives a sandboxed session (`--settings`) whose value holds it in, each by its
/// path and value: the one table the launch is built from (`launch::apply`) and managed files are
/// judged by (`widening`). The user's own settings can't change them, as `--settings` wins over
/// theirs; managed settings win over `--settings`, so a managed file that sets one otherwise
/// refuses the start. Every other key under `sandbox` refuses it in either (`SANDBOX_NARROWING`).
pub const PINNED: [(&[&str], Pin); 16] = [
    (&["sandbox", "enabled"], Bool(true)),
    // The CLI refuses to start rather than run its commands unsandboxed.
    (&["sandbox", "failIfUnavailable"], Bool(true)),
    // No retry of a refused command outside the sandbox.
    (&["sandbox", "allowUnsandboxedCommands"], Bool(false)),
    (&["sandbox", "autoAllowBashIfSandboxed"], Bool(true)),
    // Every filesystem rule, the CLI's own protections of `.git/hooks` and the like included.
    (&["sandbox", "filesystem", "disabled"], Bool(false)),
    // Lets commands get around the file deny rules (the CLI's own words).
    (&["sandbox", "allowNestedUserNamespaces"], Bool(false)),
    // The weaker sandboxes are for running inside a container, and drop what keeps commands
    // apart.
    (&["sandbox", "enableWeakerNestedSandbox"], Bool(false)),
    (&["sandbox", "enableWeakerNetworkIsolation"], Bool(false)),
    // A unix socket runs commands outside the sandbox (a tmux server, the user bus).
    (&["sandbox", "network", "allowAllUnixSockets"], Bool(false)),
    (&["sandbox", "network", "allowLocalBinding"], Bool(false)),
    // The hosts a command may reach are the sandbox's list and nothing else: without it, a call
    // can ask for hosts of its own (`allowed_domains`), which in auto mode a classifier approves,
    // not a check (the CLI's description of `allowed_domains` and `network.strictAllowlist`).
    // Refused set otherwise in the user's own file too (`PINNED_IN_USER`).
    (&["sandbox", "network", "strictAllowlist"], Bool(true)),
    // What would ask is refused, and the session carries on.
    (&["permissions", "denyInsteadOfPrompting"], Bool(true)),
    // The clone's own `.mcp.json` is the session's to write, and its servers would run on the
    // host. `--setting-sources user` doesn't load it at all (code.claude.com/docs/en/mcp, "To keep
    // a server out anyway"); this is a second guard. Not one that holds alone: in a folder the
    // user hasn't trusted, a `true` in any file it honours is enough (settings-reference,
    // `enableAllProjectMcpServers`), so a `true` in theirs refuses the start (`widening`).
    (&["enableAllProjectMcpServers"], Bool(false)),
    // claude.ai's connectors, MCP servers of the account's that would run in the session; the
    // environment turns them off too (`cage`).
    (&["disableClaudeAiConnectors"], Bool(true)),
    // `bypassPermissions` can't be turned on from the session (/permissions, a mode flag).
    (&["permissions", "disableBypassPermissionsMode"], Text("disable", &[])),
    // Edits in its clone go through; what would ask is refused (`denyInsteadOfPrompting`). A
    // managed file may ask first (`default`, refused as any ask is) or refuse what isn't allowed
    // (`dontAsk`); not plan mode, which a sandboxed session has no way out of, nor one that asks
    // less (`bypassPermissions`, `auto`).
    (&["permissions", "defaultMode"], Text("acceptEdits", &["default", "dontAsk"])),
];

/// Variables taskman sets for a sandboxed session that hold it in, each by name and value: the one
/// table the launch puts in the cage's environment and its `--settings` `env` from, which wins
/// over the user's own settings' `env` (`launch::apply`). A managed file's `env` wins over both,
/// so one that sets one of these otherwise refuses the start (`env_refusal`).
pub const ENV_PINNED: [(&str, &str); 4] = [
    // claude.ai's connectors, with `disableClaudeAiConnectors`.
    ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
    // No IDE: its extension's server is on the host, its token in a lock file in `ide/`, and its
    // tools run code there. Over `autoConnectIde`, which the seeded file sets too.
    ("CLAUDE_CODE_AUTO_CONNECT_IDE", "false"),
    ("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL", "1"),
    // No git status read on the host (`launch::NO_GIT_STATUS`), refused in any file's `env`.
    super::launch::NO_GIT_STATUS,
];

/// Pins a user's own file may not set the other way either: the CLI says it honours this one from
/// managed, `--settings` or user settings, which doesn't say that `--settings` wins.
const PINNED_IN_USER: [&str; 3] = [
    "sandbox.network.strictAllowlist",
    // Refused in the user's file as S1 lists them, whatever `--settings` wins.
    "sandbox.allowUnsandboxedCommands",
    "sandbox.enableWeakerNestedSandbox",
];

/// What a sandboxed session is given that a settings file's rules are judged against: its clone,
/// as written and where it leads, and the hosts the project's Also reachable gives it, as the
/// sandbox takes them (`sandbox::host`).
pub struct Given<'a> {
    pub clone: &'a [&'a Path],
    pub hosts: &'a [String],
}

/// The keys under `sandbox` a user's or managed file may set besides `PINNED`: lists that only
/// narrow what a session reaches, which the CLI adds to taskman's. Anything else there refuses the
/// start, naming it, so a key a later CLI adds fails closed: one that opens hosts or folders
/// (`allowedDomains`, `allowRead`) is given in the project's own rows instead, which are checked.
const SANDBOX_NARROWING: [&[&str]; 2] =
    [&["sandbox", "filesystem", "denyRead"], &["sandbox", "filesystem", "denyWrite"]];

/// Why some `sandbox` keys refuse, for the message; any other says it isn't known not to widen.
const SANDBOX_WHY: [(&str, &str); 12] = [
    (
        "sandbox.network.httpProxyPort",
        "which sends the session's commands through your own proxy instead of the sandbox's, so \
         its list of hosts wouldn't hold",
    ),
    (
        "sandbox.network.socksProxyPort",
        "which sends the session's commands through your own proxy instead of the sandbox's, so \
         its list of hosts wouldn't hold",
    ),
    ("sandbox.excludedCommands", "whose commands run outside the sandbox"),
    ("sandbox.network.allowUnixSockets", "and a unix socket can run commands outside the sandbox"),
    ("sandbox.filesystem.allowWrite", "which lets the session's commands write outside its clone"),
    (
        "sandbox.filesystem.allowRead",
        "which would open folders taskman hides from the session; list them in the project's \
         Also readable instead",
    ),
    (
        "sandbox.network.allowedDomains",
        "which would open hosts taskman hasn't checked; list them in the project's Also \
         reachable instead",
    ),
    ("sandbox.enabledPlatforms", "which can leave the sandbox off on this system"),
    ("sandbox.bwrapPath", "which chooses the program that holds the session in"),
    ("sandbox.seccomp", "which chooses the filter that keeps the session from unix sockets"),
    ("sandbox.ripgrep", "which chooses a program the CLI runs"),
    ("sandbox.credentials", "which taskman sets itself"),
];

/// Variables a settings `env` block may not set: taskman sets them for a sandboxed session (its
/// own temporary folder, the home folder and Claude's own folder), and the CLI applies the block
/// after taskman's environment, so the session would work in folders taskman didn't give it.
const ENV_MOVES: [&str; 11] = [
    "TMPDIR",
    "TMP",
    "TEMP",
    "CLAUDE_CODE_TMPDIR",
    "HOME",
    "CLAUDE_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
];

/// Why each `permissions.allow` rule a user's or managed file may not hold refuses, if one does:
/// the CLI turns some into the sandbox's own rules.
/// - `WebFetch(domain:X)` opens host X to the sandbox's commands too (the CLI's description of
///   `sandbox.network.allowManagedDomainsOnly`), and to the WebFetch tool: X must be one of the
///   project's Also reachable, without a port, as the rule opens every one. A bare `WebFetch`, or
///   one of another form, can't be told not to open every host.
/// - `Edit` and `Write` rules with a path become paths the sandbox's commands may write
///   ("Merged with paths from Edit(...) allow permission rules"): only one naming the clone's
///   folder as a whole (`//CLONE`, `//CLONE/`, `//CLONE/**`) is taken (S1, `in_clone`). Where a
///   relative one, or `/path` (from the settings file's folder), leads for the sandbox's list
///   isn't documented, so it refuses, as does one holding a space or a control character
///   anywhere, which the CLI may read otherwise than trimmed. Without a path, the file tools may
///   write anywhere.
fn allow_refusal(rule: &str, given: &Given) -> Option<String> {
    let raw = rule;
    let rule = rule.trim();
    let shown = crate::untrusted::line(rule);
    let (tool, rest) = match rule.find('(') {
        Some(at) => (rule[..at].trim(), Some(rule[at..].trim())),
        None => (rule, None),
    };
    let inner = rest.map(|r| r.strip_prefix('(').and_then(|r| r.strip_suffix(')')).map(str::trim));
    let allows = format!("allows {shown} in permissions.allow");
    // A tool's name as written, before any trimming: anything but plain letters, digits and the
    // marks MCP's names use could be read as another tool's by a CLI that trims or drops
    // characters as taskman doesn't (JavaScript's trim takes U+FEFF, for one).
    let named = raw.find('(').map_or(raw, |at| &raw[..at]);
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"_:-".contains(&b);
    if named.is_empty() || !named.bytes().all(plain) {
        return Some(format!(
            "{allows}, whose tool's name holds something other than letters, digits, _, : or -, \
             so which tool the CLI takes it for isn't certain: write the name plainly, or take \
             the rule out"
        ));
    }
    // Told apart whatever their case, should the CLI match names so.
    let tool = tool.to_ascii_lowercase();
    match tool.as_str() {
        "webfetch" => match inner {
            None => Some(format!(
                "{allows}, which may open every host to the sandbox's commands; list hosts in \
                 the project's Also reachable instead"
            )),
            Some(inner) => {
                let domain = inner.and_then(|r| {
                    let (head, host) = r.split_at_checked("domain:".len())?;
                    head.eq_ignore_ascii_case("domain:").then_some(host)
                });
                match domain.map(super::host) {
                    Some(Ok(host)) if given.hosts.contains(&host) => None,
                    Some(Ok(_)) => Some(format!(
                        "{allows}, which opens that host to the sandbox's commands too: list it in \
                         the project's Also reachable as well, without a port"
                    )),
                    Some(Err(why)) => Some(format!(
                        "{allows}, which opens it to the sandbox's commands too, where Also \
                         reachable refuses it ({why})"
                    )),
                    None => Some(format!(
                        "{allows}, which isn't a form taskman can check; write it as \
                         WebFetch(domain:HOST)"
                    )),
                }
            }
        },
        "edit" | "write" | "multiedit" | "notebookedit" if rest.is_none() => Some(format!(
            "{allows}, which lets the file tools, which run outside the sandbox, change any file \
             without asking"
        )),
        "edit" | "write" | "multiedit" | "notebookedit"
            if raw.contains(|c: char| c.is_whitespace() || c.is_control()) =>
        {
            Some(format!(
                "{allows}, which holds a space or another character that isn't seen, so where \
                 the CLI takes it to lead isn't certain: write it as //CLONE/** with nothing \
                 around it, or take it out"
            ))
        }
        "edit" | "write" | "multiedit" | "notebookedit" => match inner.flatten() {
            Some(p) if in_clone(p, given.clone) == Some(true) => None,
            Some(p) if in_clone(p, given.clone) == Some(false) => Some(format!(
                "{allows}, part of the clone, which the CLI turns into paths the sandbox's \
                 commands may write and a session could replace with links out of the clone: \
                 write it for the clone's whole folder (//CLONE/**), or take it out"
            )),
            _ => Some(format!(
                "{allows}, which the CLI also turns into a folder the sandbox's commands may \
                 write outside the clone, or where taskman can't tell it leads: write it for the \
                 clone's whole folder (//CLONE/**), or take it out"
            )),
        },
        _ => None,
    }
}

/// Whether an `Edit` or `Write` rule's path `pattern` keeps to a clone, `clone` as written and
/// where it leads: Some(true) when it names the clone's folder as a whole (`//clone`, `//clone/`
/// or `//clone/**`), Some(false) when it names part of the clone (a folder or file in it, or a
/// glob over them), and None otherwise. A `.` or `..` anywhere in it, a backslash, which a
/// matcher may take for an escape, or a brace, which expands into another path (`{a,..}`), keeps
/// it from either: where it leads once normalised or expanded isn't the path it names. Part of
/// the clone refuses as well (spec's F3): the CLI turns the rule into paths the sandbox's commands
/// may write, and the session can replace any of them with a link, which whether Claude Code's
/// sandbox follows isn't known yet.
fn in_clone(pattern: &str, clone: &[&Path]) -> Option<bool> {
    let abs = pattern.strip_prefix("//")?;
    if abs.contains(['\\', '{', '}']) || abs.contains("..") || abs.split('/').any(|s| s == ".") {
        return None;
    }
    let path = format!("/{abs}");
    clone.iter().filter_map(|c| c.to_str()).find_map(|c| {
        let c = c.strip_suffix('/').unwrap_or(c);
        // The clone's own folder, or anything in it: never a sibling that starts the same.
        let rest = if path == c { "" } else { path.strip_prefix(c)?.strip_prefix('/')? };
        Some(matches!(rest, "" | "**"))
    })
}

/// A settings file as the preflight's thread read it.
#[derive(Debug, Clone)]
pub struct File {
    pub path: PathBuf,
    /// Managed (`files`): it wins over `--settings`.
    pub managed: bool,
    /// Its text; Ok(None) when it isn't there, Err with why it couldn't be read.
    pub text: Result<Option<String>, String>,
}

impl File {
    /// Reads `path` (`read_capped`, at most `SETTINGS_MOST`).
    pub fn read(path: PathBuf, managed: bool) -> File {
        let text = read_capped(&path, SETTINGS_MOST);
        File { path, managed, text }
    }
}

/// The most of a settings file read: far more than any is.
const SETTINGS_MOST: u64 = 4 << 20;

/// The most of the CLI's own `.claude.json` read: it keeps each folder's history too, so it grows.
/// Parsed whole, a file this size can take several times as much memory for the moment the check
/// runs, on the preflight's thread.
pub const CLAUDE_JSON_MOST: u64 = 64 << 20;

/// The text of the file at `path`, read without waiting (`O_NONBLOCK`), so a named pipe or a device
/// is never read: Ok(None) when it isn't there, Err when it isn't a plain file, is over `most`
/// bytes, isn't UTF-8 or can't be read. A link is followed, as the user's own files are links
/// under stow or home-manager. Read only: nothing is locked or written.
pub fn read_capped(path: &Path, most: u64) -> Result<Option<String>, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("it isn't a plain file".into());
    }
    if meta.len() > most {
        return Err(format!("it's over {} MiB", most >> 20));
    }
    let mut bytes = Vec::new();
    file.take(most + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > most {
        return Err(format!("it's over {} MiB", most >> 20));
    }
    String::from_utf8(bytes).map(Some).map_err(|_| "it isn't UTF-8 text".into())
}

/// Why a sandboxed session can't start in the clone at `clone` (each of its paths: as written and
/// resolved) with the CLI's own `.claude.json`, read as `text` from `path`: its entry for the
/// clone's folder (`projects[path]`, which a clone made where an earlier one was inherits) names
/// MCP servers of the folder's own (local scope, which load whatever the setting sources) or
/// approves the clone's `.mcp.json` servers. taskman never writes the file: the message names the
/// CLI's own commands. One that can't be read, or isn't JSON, refuses too.
pub fn claude_json_refusal(
    path: &Path,
    text: &Result<Option<String>, String>,
    clone: &[&Path],
) -> Option<String> {
    let shown = crate::store::tilde(path);
    let text = match text {
        Ok(Some(t)) => t,
        Ok(None) => return None,
        Err(why) if why.starts_with("it's over") => {
            return Some(format!(
                "{shown} {why}, too big for taskman to check which MCP servers it gives the \
                 clone's folder: Claude Code keeps every folder's history there, so remove the \
                 entries under \"projects\" for folders you no longer use, or turn Sandbox off for \
                 this project"
            ));
        }
        Err(why) => {
            return Some(format!(
                "{shown} can't be read ({why}), so taskman can't tell which MCP servers it gives \
                 the clone's folder: make it a readable file, or turn Sandbox off for this project"
            ));
        }
    };
    let v = match serde_json::from_str::<Value>(text) {
        Ok(v) if v.is_object() => v,
        _ => {
            return Some(format!(
                "{shown} isn't valid JSON, so taskman can't tell which MCP servers it gives the \
                 clone's folder: fix or move it, or turn Sandbox off for this project"
            ));
        }
    };
    if set(&v["primaryApiKey"]) {
        return Some(format!(
            "{shown} holds an API key (primaryApiKey), and sandboxed sessions use only a Claude \
             account's login: run /login with a Claude account, or turn Sandbox off for this \
             project"
        ));
    }
    let projects = v["projects"].as_object()?;
    let entry = clone.iter().find_map(|c| projects.get(c.to_str()?))?;
    let folder = crate::untrusted::path(clone[0]);
    if let Some(servers) = entry["mcpServers"].as_object().filter(|o| !o.is_empty()) {
        let names: Vec<String> =
            servers.keys().map(|k| crate::untrusted::line(k).to_string()).collect();
        return Some(format!(
            "{shown} gives {folder} MCP servers of its own ({}), which would run outside the \
             sandbox: run `claude mcp remove --scope local NAME` there for each, to start \
             sandboxed",
            names.join(", ")
        ));
    }
    if set(&entry["enabledMcpjsonServers"]) || set(&entry["enableAllProjectMcpServers"]) {
        return Some(format!(
            "{shown} approves the MCP servers in {folder}'s .mcp.json, which the session can \
             write: run `claude mcp reset-project-choices` there, to start sandboxed"
        ));
    }
    None
}

/// The policy folders a session's CLI may read, given the environment `env` it inherits: `POLICY`,
/// and the one `POLICY_VAR` names. Err when that isn't an absolute path.
pub fn policy_folders(
    env: &[(std::ffi::OsString, std::ffi::OsString)],
) -> Result<Vec<PathBuf>, String> {
    let mut out = vec![PathBuf::from(POLICY)];
    if let Some((_, v)) = env.iter().find(|(k, _)| k == POLICY_VAR).filter(|(_, v)| !v.is_empty()) {
        let dir = PathBuf::from(v);
        if !dir.is_absolute() {
            return Err(format!(
                "{POLICY_VAR} is {}, which isn't an absolute path, so taskman can't tell which \
                 managed settings the CLI would read: unset it or make it absolute where taskman \
                 starts, or turn Sandbox off for this project",
                crate::untrusted::path(&dir)
            ));
        }
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    Ok(out)
}

/// The files in the managed drop-in folder `dir` (`DROP_INS`): none when it isn't there, Err when
/// it is and can't be listed, which refuses the start as an unreadable file does.
pub fn drop_ins(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unlisted(dir, &e)),
    };
    entries.map(|e| e.map(|e| e.path()).map_err(|e| unlisted(dir, &e))).collect()
}

fn unlisted(dir: &Path, e: &std::io::Error) -> String {
    format!(
        "{} can't be listed ({e}), so taskman can't tell what managed settings say: ask whoever \
         manages Claude Code on this computer, or turn Sandbox off for this project",
        crate::untrusted::path(dir)
    )
}

/// The settings files a sandboxed session gets: the user's own in Claude Code's folder `home`
/// (`Cli::home`); for each policy folder (`policy_folders`, with its drop-ins as `drop_ins`
/// listed them) its managed file and its drop-ins in name order; and Claude Desktop's.
pub fn files(home: &Path, policies: &[(PathBuf, Vec<PathBuf>)]) -> Vec<(PathBuf, bool)> {
    let mut out = vec![(home.join("settings.json"), false)];
    for (folder, drop_ins) in policies {
        let mut ins: Vec<PathBuf> = (drop_ins.iter())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .cloned()
            .collect();
        ins.sort();
        out.push((folder.join(MANAGED), true));
        out.extend(ins.into_iter().map(|p| (p, true)));
    }
    out.push((PathBuf::from(DESKTOP_MANAGED), true));
    out
}

/// The paths the settings' `env` blocks name, for `Seen::look`.
pub fn named(files: &[File]) -> Vec<PathBuf> {
    files
        .iter()
        .filter_map(|f| parsed(f).ok().flatten())
        .flat_map(|v| env::named(&env_of(&v)))
        .collect()
}

/// Why a sandboxed session can't start with these settings files, if it can't; `seen` and
/// `writable` are what the environment rules go by (`env::judge`).
pub fn refusal(files: &[File], seen: &Seen, writable: &Writable, given: &Given) -> Option<String> {
    files.iter().find_map(|f| {
        let shown = crate::store::tilde(&f.path);
        let v = match parsed(f) {
            Ok(Some(v)) => v,
            Ok(None) => return None,
            Err(why) if f.managed => {
                return Some(format!(
                    "{shown} can't be read ({why}), so taskman can't tell what it lets a session \
                     do: ask whoever manages Claude Code on this computer, or turn Sandbox off \
                     for this project"
                ));
            }
            Err(why) => {
                return Some(format!(
                    "{shown} can't be read ({why}), so taskman can't tell what it lets a session \
                     do: fix or remove the file named"
                ));
            }
        };
        if let Some(why) = login_refusal(&v) {
            let what = if f.managed {
                "ask whoever manages Claude Code on this computer"
            } else {
                "take it out and run /login with a Claude account"
            };
            return Some(format!(
                "{shown} {why}, and sandboxed sessions use only the login in Claude Code's folder: \
                 {what}, or turn Sandbox off for this project"
            ));
        }
        let why = (widening(&v, f.managed, given))
            .or_else(|| plugin_refusal(&v, f.managed))
            .or_else(|| env_refusal(&v, f.managed, seen, writable))?;
        Some(if f.managed {
            format!(
                "{shown} {why}. It's managed settings, so sandboxed sessions can't start while \
                 it's set: ask whoever manages Claude Code on this computer, or turn Sandbox off \
                 for this project"
            )
        } else {
            format!(
                "{shown} {why}: take it out to start sandboxed (it applies to every Claude \
                 session of yours), or turn Sandbox off for this project"
            )
        })
    })
}

/// File `f`'s settings: Ok(None) when it isn't there, Err when it can't be read or isn't a JSON
/// object.
fn parsed(f: &File) -> Result<Option<Value>, String> {
    let Some(text) = f.text.clone()? else { return Ok(None) };
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => Ok(Some(v)),
        Ok(_) => Err("it isn't a JSON object".into()),
        Err(e) => Err(format!("it isn't valid JSON: {e}")),
    }
}

/// Whether a setting's value counts as set: anything but nothing, `null`, `false`, an empty list
/// or an empty object. A lone value counts, as the CLI takes some for a list of one.
fn set(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

/// Each value under `v` that isn't an object, or is an empty one, with its path from `at`; other
/// objects are gone into. An empty object at a pinned key is a value the pin doesn't take.
fn leaves<'a>(v: &'a Value, at: &mut Vec<String>, out: &mut Vec<(String, &'a Value)>) {
    match v {
        Value::Object(o) if !o.is_empty() => {
            for (k, v) in o {
                at.push(k.clone());
                leaves(v, at, out);
                at.pop();
            }
        }
        _ => out.push((at.join("."), v)),
    }
}

/// The variables that give Claude Code a login other than the one in its folder: an API key, a
/// token, or another provider's. A sandboxed session uses only the folder's (S1).
pub const LOGIN_VARS: [&str; 7] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    // Not a login, but where the login is sent.
    "ANTHROPIC_BASE_URL",
];

/// What a settings value `v` sets that gives Claude Code a login other than its folder's, as
/// "sets …": `apiKeyHelper`, or one of `LOGIN_VARS` in its `env`.
fn login_refusal(v: &Value) -> Option<String> {
    if set(&v["apiKeyHelper"]) && v["apiKeyHelper"] != "" {
        return Some("sets apiKeyHelper, a command that gives Claude Code a key".into());
    }
    let env = v["env"].as_object()?;
    let name = LOGIN_VARS.iter().find(|n| env.get(**n).is_some_and(|v| set(v) && *v != ""))?;
    Some(format!(
        "sets {name} in env, a login other than a Claude account's, or another place to send it"
    ))
}

/// What a settings value `v` sets that lets a sandboxed session out, as "sets …, which …";
/// `managed` for a managed file, which wins over taskman's `--settings` (`PINNED`).
fn widening(v: &Value, managed: bool, given: &Given) -> Option<String> {
    let said = |p: &str, what: &str| Some(format!("sets {p}, {what}"));
    let pinned = |path: &str, value: &Value| {
        let (_, pin) = PINNED.iter().find(|(p, _)| p.join(".") == path)?;
        let checked = managed || PINNED_IN_USER.contains(&path);
        // In a managed file even null, which the merge may keep over taskman's value.
        Some(!checked || pin.holds(value) || (!managed && value.is_null()))
    };
    let wins = "which wins over what taskman sets to hold the session in";
    // A value that isn't an object where a pin's path goes would replace taskman's under it.
    if managed {
        for (path, _) in PINNED {
            for k in 1..path.len() {
                let found = path[..k].iter().try_fold(v, |v, key| v.get(*key));
                if found.is_some_and(|x| !x.is_object()) {
                    return said(&path[..k].join("."), wins);
                }
            }
        }
    }
    let mut found = Vec::new();
    leaves(&v["sandbox"], &mut vec!["sandbox".into()], &mut found);
    for (path, value) in found {
        let shown = crate::untrusted::line(&path).to_string();
        match pinned(&path, value) {
            Some(true) => continue,
            Some(false) => return said(&shown, wins),
            None => {}
        }
        if !set(value) || SANDBOX_NARROWING.iter().any(|p| p.join(".") == path) {
            continue;
        }
        let why =
            SANDBOX_WHY.iter().find(|(k, _)| path == *k || path.starts_with(&format!("{k}.")));
        return said(
            &shown,
            why.map_or("which taskman can't tell doesn't widen the sandbox", |(_, w)| *w),
        );
    }
    // Every pin, from the table the launch is built from, not only those under `sandbox`.
    for (path, pin) in PINNED {
        let Some(value) = path.iter().try_fold(v, |v, k| v.get(*k)) else { continue };
        let path = path.join(".");
        if pinned(&path, value) == Some(false) {
            return match (pin, value.as_str()) {
                (Text(..), Some(text)) => {
                    said(&format!("{path} to {}", crate::untrusted::line(text)), wins)
                }
                _ => said(&path, wins),
            };
        }
    }
    let perms = &v["permissions"];
    if set(&perms["additionalDirectories"]) {
        return said(
            "permissions.additionalDirectories",
            "which lets the session's file tools work outside its clone",
        );
    }
    let allow: Vec<&str> = match &perms["allow"] {
        Value::String(r) => vec![r],
        a => a.as_array().into_iter().flatten().filter_map(Value::as_str).collect(),
    };
    if let Some(why) = allow.into_iter().find_map(|r| allow_refusal(r, given)) {
        return Some(why);
    }
    if perms["defaultMode"].as_str() == Some("bypassPermissions") {
        return said("permissions.defaultMode to bypassPermissions", "which asks nothing");
    }
    // Whatever `--settings` says, as their own approval of the clone's servers.
    let project_mcp = "which starts the servers in the clone's .mcp.json, which the session can \
                       write, outside the sandbox";
    if set(&v["enableAllProjectMcpServers"]) {
        return said("enableAllProjectMcpServers", project_mcp);
    }
    if set(&v["enabledMcpjsonServers"]) {
        return said("enabledMcpjsonServers", project_mcp);
    }
    None
}

/// A settings `env` value that the environment rules would drop from or refuse, that would set
/// git's configuration over the pins, or that moves the folders taskman gives a session
/// (`ENV_MOVES`), as "sets env.NAME …"; and in a `managed` file, one that sets a pinned
/// variable otherwise (`ENV_PINNED`). The CLI applies these after taskman's environment, and
/// taskman can't change the file.
fn env_refusal(v: &Value, managed: bool, seen: &Seen, writable: &Writable) -> Option<String> {
    for (name, value) in env_of(v) {
        let text = name.to_string_lossy();
        let shown = crate::untrusted::line(&text).to_string();
        if env::overrides_pins(&text) {
            return Some(format!(
                "sets env.{shown}, which would set git's configuration over what keeps the CLI's \
                 own git from running the clone's programs"
            ));
        }
        if ENV_MOVES.contains(&&*text) {
            return Some(format!(
                "sets env.{shown}, which would move a folder taskman gives a sandboxed session \
                 (its temporary folder, its home folder or Claude's own)"
            ));
        }
        if text == POLICY_VAR {
            return Some(format!(
                "sets env.{shown}, which would move where the CLI reads managed settings from"
            ));
        }
        if text == super::launch::NO_GIT_STATUS.0 {
            return Some(format!(
                "sets env.{shown}, which would have the CLI's own git read the clone's files on \
                 the host, where its programs run (taskman turns that off)"
            ));
        }
        if managed && let Some((_, pin)) = ENV_PINNED.iter().find(|(n, _)| text == *n) {
            if value != *pin {
                return Some(format!(
                    "sets env.{shown} otherwise than taskman's {pin}, which wins over what \
                     taskman sets to hold the session in"
                ));
            }
            continue;
        }
        match env::judge(&name, &value, seen, writable) {
            Ok(None) => {}
            Ok(Some(f)) => {
                return Some(format!(
                    "sets env.{shown}, where {}, and its programs would be found there outside \
                     the sandbox (the CLI doesn't expand $VARIABLES there)",
                    env::entry_why(&f.dropped, f.why)
                ));
            }
            Err(why) => return Some(format!("sets env.{shown}: {why}")),
        }
    }
    None
}

/// The plugins the user's own files name in `enabledPlugins`, on or off: a sandboxed session's
/// `--settings` turns each off, as its servers and hooks would run in the session. Managed files'
/// win over `--settings`, so one that turns a plugin on refuses the start (`plugin_refusal`).
pub fn plugins(files: &[File]) -> Vec<String> {
    let mut names: Vec<String> = (files.iter().filter(|f| !f.managed))
        .filter_map(|f| parsed(f).ok().flatten())
        .flat_map(|v| {
            v["enabledPlugins"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| k.clone())
                .collect::<Vec<_>>()
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Why managed settings `v` can't be held to no plugins: they turn one on, over `--settings`.
fn plugin_refusal(v: &Value, managed: bool) -> Option<String> {
    let on = v["enabledPlugins"].as_object()?.iter().find(|(_, on)| set(on))?;
    managed.then(|| {
        format!(
            "turns on plugin {}, whose servers and hooks would run in a sandboxed session",
            crate::untrusted::line(on.0)
        )
    })
}

/// The names file `f`'s `env` block sets, if it reads.
pub fn env_names(f: &File) -> Vec<String> {
    let v = parsed(f).ok().flatten();
    let names = v.iter().flat_map(env_of).map(|(k, _)| k.to_string_lossy().into_owned());
    names.collect()
}

/// A settings value's `env` block, as name and value pairs; values that aren't strings are left
/// out, as the CLI leaves them.
fn env_of(v: &Value) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    (v["env"].as_object().into_iter().flatten())
        .filter_map(|(k, v)| Some((OsStr::new(k).to_os_string(), v.as_str()?.into())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    const MANAGED_FILE: &str = "/etc/claude-code/managed-settings.json";

    fn file(text: &str, managed: bool) -> File {
        let path = PathBuf::from(if managed {
            MANAGED_FILE
        } else {
            "/home/tester/.claude/settings.json"
        });
        File { path, managed, text: Ok(Some(text.into())) }
    }

    fn refused(text: &str, managed: bool) -> Option<String> {
        let seen = Seen::from([
            (PathBuf::from("/usr/bin"), Some(PathBuf::from("/usr/bin"))),
            (PathBuf::from("/clone/bin"), Some(PathBuf::from("/clone/bin"))),
        ]);
        let w = vec![PathBuf::from("/clone")];
        let given = Given { clone: &[Path::new("/clone")], hosts: &["github.com".into()] };
        refusal(&[file(text, managed)], &seen, &Writable(&w), &given)
    }

    /// Every plugin the user's files name is turned off for a sandboxed session; managed files'
    /// win over that, so one that turns a plugin on refuses the start, and one that turns it off
    /// doesn't.
    #[test]
    fn plugins_are_turned_off_or_refuse_the_start() {
        let user = r#"{"enabledPlugins":{"lint@acme":true,"docs@acme":false}}"#;
        let other = file(r#"{"enabledPlugins":{"lint@acme":true,"x@y":true}}"#, false);
        let managed = file(r#"{"enabledPlugins":{"held@acme":true}}"#, true);
        assert_eq!(
            plugins(&[file(user, false), other, managed]),
            ["docs@acme", "lint@acme", "x@y"]
        );
        assert_eq!(refused(user, false), None);
        let why = refused(r#"{"enabledPlugins":{"held@acme":true}}"#, true).unwrap();
        assert!(why.contains("plugin held@acme") && why.contains("managed"), "{why}");
        assert_eq!(refused(r#"{"enabledPlugins":{"held@acme":false}}"#, true), None);
        assert!(plugins(&[file("not json", false)]).is_empty());
    }

    /// A login other than the one in Claude Code's folder refuses, naming the setting and its
    /// file, with what to do: `apiKeyHelper`, or a key, a token or another provider in `env`. An
    /// empty one is no login. `primaryApiKey` in the CLI's own file refuses too.
    #[test]
    fn a_login_other_than_a_claude_accounts_refuses() {
        for (text, said) in [
            (r#"{"apiKeyHelper":"~/bin/key"}"#, "sets apiKeyHelper"),
            (r#"{"env":{"ANTHROPIC_API_KEY":"sk-mock"}}"#, "sets ANTHROPIC_API_KEY in env"),
            (r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"t"}}"#, "sets ANTHROPIC_AUTH_TOKEN in env"),
            (r#"{"env":{"CLAUDE_CODE_USE_BEDROCK":"1"}}"#, "sets CLAUDE_CODE_USE_BEDROCK in env"),
            (r#"{"env":{"CLAUDE_CODE_USE_VERTEX":"1"}}"#, "sets CLAUDE_CODE_USE_VERTEX in env"),
            (r#"{"env":{"CLAUDE_CODE_USE_FOUNDRY":"1"}}"#, "sets CLAUDE_CODE_USE_FOUNDRY in env"),
            (r#"{"env":{"CLAUDE_CODE_OAUTH_TOKEN":"t"}}"#, "sets CLAUDE_CODE_OAUTH_TOKEN in env"),
            (r#"{"env":{"ANTHROPIC_BASE_URL":"https://x"}}"#, "sets ANTHROPIC_BASE_URL in env"),
        ] {
            let why = refused(text, false).unwrap_or_default();
            assert!(why.starts_with("~/.claude/settings.json ") && why.contains(said), "{why}");
            assert!(why.contains("run /login with a Claude account"), "{why}");
            let why = refused(text, true).unwrap_or_default();
            assert!(why.starts_with(MANAGED_FILE) && why.contains(said), "{why}");
            assert!(why.contains("ask whoever manages Claude Code"), "{why}");
        }
        assert_eq!(refused(r#"{"env":{"ANTHROPIC_API_KEY":""},"apiKeyHelper":""}"#, false), None);
        let path = Path::new("/home/tester/.claude.json");
        let why =
            claude_json_refusal(path, &Ok(Some(r#"{"primaryApiKey":"sk-mock"}"#.into())), &[])
                .unwrap_or_default();
        assert!(why.contains("holds an API key (primaryApiKey)"), "{why}");
        assert!(why.contains("run /login with a Claude account"), "{why}");
    }

    #[test]
    fn each_widening_setting_refuses_the_start_naming_it() {
        for (text, named) in [
            (r#"{"sandbox":{"network":{"httpProxyPort":8080}}}"#, "httpProxyPort"),
            (r#"{"sandbox":{"network":{"socksProxyPort":1080}}}"#, "socksProxyPort"),
            (r#"{"sandbox":{"excludedCommands":["docker"]}}"#, "excludedCommands"),
            (r#"{"sandbox":{"network":{"allowUnixSockets":["/x.sock"]}}}"#, "allowUnixSockets"),
            (r#"{"sandbox":{"filesystem":{"allowWrite":["~/x"]}}}"#, "allowWrite"),
            (r#"{"permissions":{"additionalDirectories":["/x"]}}"#, "additionalDirectories"),
            (r#"{"permissions":{"allow":["Edit(~/**)"]}}"#, "Edit(~/**)"),
            (r#"{"permissions":{"allow":["Write(/etc/x)"]}}"#, "Write(/etc/x)"),
            (r#"{"permissions":{"allow":["Edit(../**)"]}}"#, "Edit(../**)"),
            (r#"{"permissions":{"allow":["Edit(//etc/**)"]}}"#, "Edit(//etc/**)"),
            (r#"{"permissions":{"allow":["Edit"]}}"#, "Edit"),
            (r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#, "bypassPermissions"),
            (r#"{"env":{"PATH":"./bin:/usr/bin"}}"#, "env.PATH"),
            (r#"{"env":{"LD_PRELOAD":"/clone/x.so"}}"#, "env.LD_PRELOAD"),
            (r#"{"env":{"NODE_OPTIONS":"--require ./x.js"}}"#, "env.NODE_OPTIONS"),
            (r#"{"env":{"GIT_CONFIG_COUNT":"1"}}"#, "env.GIT_CONFIG_COUNT"),
            (r#"{"sandbox":{"enabledPlatforms":["macos"]}}"#, "sandbox.enabledPlatforms"),
            (r#"{"sandbox":{"bwrapPath":"./bwrap"}}"#, "sandbox.bwrapPath"),
            (r#"{"sandbox":{"seccomp":{"bpfPath":"/x"}}}"#, "sandbox.seccomp.bpfPath"),
            (r#"{"sandbox":{"ripgrep":{"command":"rg"}}}"#, "sandbox.ripgrep.command"),
            (r#"{"sandbox":{"filesystem":{"allowRead":["~"]}}}"#, "Also readable"),
            (r#"{"sandbox":{"network":{"allowedDomains":["x.com"]}}}"#, "Also reachable"),
            (r#"{"sandbox":{"aKeyALaterCliAdds":1}}"#, "sandbox.aKeyALaterCliAdds"),
            // A lone value, which the CLI may take for a list of one.
            (r#"{"sandbox":{"excludedCommands":"docker"}}"#, "excludedCommands"),
            (r#"{"sandbox":{"filesystem":{"allowWrite":"~/x"}}}"#, "allowWrite"),
            (r#"{"permissions":{"additionalDirectories":"/x"}}"#, "additionalDirectories"),
            (r#"{"permissions":{"allow":"Edit(~/**)"}}"#, "Edit(~/**)"),
            (r#"{"permissions":{"allow":["MultiEdit(/x)"]}}"#, "MultiEdit(/x)"),
            (r#"{"permissions":{"allow":["NotebookEdit"]}}"#, "NotebookEdit"),
            (r#"{"enableAllProjectMcpServers":true}"#, "enableAllProjectMcpServers"),
            (r#"{"enabledMcpjsonServers":["x"]}"#, "enabledMcpjsonServers"),
            (r#"{"env":{"TMPDIR":"/tmp"}}"#, "env.TMPDIR"),
            (r#"{"env":{"CLAUDE_CODE_TMPDIR":"/tmp/x"}}"#, "env.CLAUDE_CODE_TMPDIR"),
            (r#"{"env":{"HOME":"/home/x"}}"#, "env.HOME"),
            (r#"{"env":{"CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS":"0"}}"#, "own git read"),
            (r#"{"env":{"CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS":""}}"#, "own git read"),
            (r#"{"env":{"CLAUDE_CONFIG_DIR":"cfg"}}"#, "env.CLAUDE_CONFIG_DIR"),
            (r#"{"env":{"XDG_CONFIG_HOME":"/x"}}"#, "env.XDG_CONFIG_HOME"),
            (r#"{"env":{"BUN_OPTIONS":"--preload ./x.ts"}}"#, "env.BUN_OPTIONS"),
            (r#"{"env":{"OPENSSL_CONF":"./o.cnf"}}"#, "env.OPENSSL_CONF"),
            (r#"{"env":{"BASH_ENV":"/clone/x"}}"#, "env.BASH_ENV"),
            (r#"{"env":{"GIT_EXEC_PATH":"/gone"}}"#, "env.GIT_EXEC_PATH"),
            (r#"{"env":{"CLAUDE_CODE_PLUGIN_DIRS":"./p"}}"#, "env.CLAUDE_CODE_PLUGIN_DIRS"),
            (r#"{"env":{"CLAUDE_CODE_SHELL":"/clone/sh"}}"#, "env.CLAUDE_CODE_SHELL"),
            (r#"{"env":{"CLAUDE_CODE_MANAGED_SETTINGS_PATH":"/x"}}"#, "managed settings from"),
            // An Edit or Write rule with a path outside the clone, or one that isn't absolute, as
            // where that leads for the sandbox's list isn't documented.
            (r#"{"permissions":{"allow":["Edit(./src/**)"]}}"#, "Edit(./src/**)"),
            (r#"{"permissions":{"allow":["Write(src/*.rs)"]}}"#, "Write(src/*.rs)"),
            (r#"{"permissions":{"allow":["Edit(//clone/../etc/**)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit(//clonex/**)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit(///**)"]}}"#, "(//CLONE/**)"),
            // `..` after a glob, `.` anywhere, a backslash, and a glob right after the clone's
            // name, which matches its siblings.
            (r#"{"permissions":{"allow":["Edit(//clone/*/../../home/u/**)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit(//clone/./**)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit(//clone/\\.\\./**)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit(//clone*/**)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit(//clone/{a,..}/**)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit(//clone/{.,x}./**)"]}}"#, "(//CLONE/**)"),
            // A folder deeper in the clone, which the session could make a link.
            (r#"{"permissions":{"allow":["Edit(//clone/src/**)"]}}"#, "replace with links"),
            (r#"{"permissions":{"allow":["Write(//clone/build)"]}}"#, "replace with links"),
            // A glob over part of the clone, whose matches the session could make links.
            (r#"{"permissions":{"allow":["Write(//clone/*.md)"]}}"#, "replace with links"),
            (r#"{"permissions":{"allow":["Edit(//clone/*/.config/**)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit(//clone/**/build/**)"]}}"#, "replace with links"),
            (r#"{"permissions":{"allow":["Write(//clone/*/x)"]}}"#, "replace with links"),
            (r#"{"permissions":{"allow":["Edit(//clone/*/[.][.]/x/**)"]}}"#, "replace with links"),
            (r#"{"permissions":{"allow":["Edit(//clone/**/*.rs)"]}}"#, "replace with links"),
            // Spaces or unseen characters anywhere, which the CLI may not trim as taskman would.
            (r#"{"permissions":{"allow":["Edit(//clone/** )"]}}"#, "isn't seen"),
            (r#"{"permissions":{"allow":[" Edit(//clone/**)"]}}"#, "write the name plainly"),
            (r#"{"permissions":{"allow":["Edit(//clone/**)\n"]}}"#, "isn't seen"),
            (r#"{"permissions":{"allow":["Edit(\u00a0//clone/**)"]}}"#, "isn't seen"),
            (r#"{"permissions":{"allow":["Write(//clone/**\u0085)"]}}"#, "isn't seen"),
            (r#"{"permissions":{"allow":["Edit (//clone/**)"]}}"#, "write the name plainly"),
            // Characters a CLI could trim or drop that taskman's own trim doesn't, in any rule's
            // tool's name.
            (r#"{"permissions":{"allow":["\ufeffEdit(//home/u/.config/**)"]}}"#, "name plainly"),
            (r#"{"permissions":{"allow":["Edit\ufeff(//home/u/.config/**)"]}}"#, "name plainly"),
            (r#"{"permissions":{"allow":["\u200bWrite(//home/u/**)"]}}"#, "name plainly"),
            (r#"{"permissions":{"allow":["Wr\u2060ite(//home/u/**)"]}}"#, "name plainly"),
            (r#"{"permissions":{"allow":["\ufeffWebFetch"]}}"#, "name plainly"),
            (r#"{"permissions":{"allow":[" Bash(ls)"]}}"#, "name plainly"),
            // A WebFetch host the project's Also reachable doesn't give, or gives with a port.
            (
                r#"{"permissions":{"allow":["WebFetch(domain:example.com)"]}}"#,
                "Also reachable as well",
            ),
            // Pins that S1 refuses set the other way in the user's file too.
            (r#"{"sandbox":{"allowUnsandboxedCommands":true}}"#, "allowUnsandboxedCommands"),
            (r#"{"sandbox":{"enableWeakerNestedSandbox":true}}"#, "enableWeakerNestedSandbox"),
            // A WebFetch rule opens its host to the sandbox's commands.
            (r#"{"permissions":{"allow":["WebFetch(domain:localhost)"]}}"#, "localhost"),
            (r#"{"permissions":{"allow":["WebFetch(domain:169.254.169.254)"]}}"#, "169.254"),
            (r#"{"permissions":{"allow":["WebFetch(domain:*.internal)"]}}"#, "wildcards"),
            (r#"{"permissions":{"allow":"WebFetch(domain:localhost)"}}"#, "Also reachable"),
            (r#"{"permissions":{"allow":["WebFetch"]}}"#, "every host"),
            (r#"{"permissions":{"allow":["WebFetch(https://x.com/*)"]}}"#, "WebFetch(domain:HOST)"),
            (r#"{"permissions":{"allow":["WebFetch()"]}}"#, "isn't a form taskman can check"),
            // Whatever the case, should the CLI match tool names so.
            (r#"{"permissions":{"allow":["webfetch(DOMAIN:localhost)"]}}"#, "Also reachable"),
            (r#"{"permissions":{"allow":["edit(./x)"]}}"#, "(//CLONE/**)"),
            (r#"{"permissions":{"allow":["Edit"]}}"#, "change any file without asking"),
            (r#"{"permissions":{"allow":["Write(./x)"]}}"#, "(//CLONE/**)"),
            (r#"{"sandbox":{"network":{"strictAllowlist":false}}}"#, "strictAllowlist"),
        ] {
            for managed in [false, true] {
                let why = refused(text, managed).unwrap_or_else(|| panic!("taken: {text}"));
                assert!(why.contains(named), "{why}");
                // Its file, by name.
                let file = if managed { MANAGED_FILE } else { "~/.claude/settings.json" };
                assert!(why.starts_with(&format!("{file} ")), "{why}");
                let then = if managed {
                    "ask whoever manages Claude Code on this computer, or turn Sandbox off for \
                     this project"
                } else {
                    "take it out to start sandboxed (it applies to every Claude session of \
                     yours), or turn Sandbox off for this project"
                };
                assert!(why.ends_with(then), "{why}");
                assert_eq!(why.matches("to start sandboxed").count(), usize::from(!managed));
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        /// The only Edit or Write rules taken name the clone's folder as a whole (`//clone`,
        /// `//clone/`, `//clone/**`) with nothing around it, whatever segments follow it: `..`
        /// and `.` after a glob, empty ones, backslashes, brackets, a sibling's name, a deeper
        /// folder, and spaces or control characters at either end of the rule or of its path.
        #[test]
        fn a_rule_taken_keeps_to_the_clone(
            segments in proptest::collection::vec(
                proptest::sample::select(vec![
                    "..", ".", "", "a", "*", "**", "*.md", "a\\b", "\\..", "clone", "clonex",
                    "clone*", "{a,..}", "{.,x}.", ".", "[.][.]", ".config", "?",
                ]),
                0..6,
            ),
            under in proptest::bool::ANY,
            tool in proptest::sample::select(vec![
                "Edit", "Write", "edit", "Ed\u{85}it", "Wr ite", "\u{feff}Edit", "Edit\u{200b}",
                "Wr\u{2060}ite",
            ]),
            ends in proptest::collection::vec(
                proptest::sample::select(vec![
                    "", "", " ", "\u{a0}", "\n", "\u{85}", "\t", "\0", "\u{feff}", "\u{200b}",
                    "\u{2060}",
                ]),
                4,
            ),
        ) {
            let pattern = format!("//{}{}", if under { "clone/" } else { "" }, segments.join("/"));
            let rule = format!("{}{tool}({}{pattern}{}){}", ends[0], ends[1], ends[2], ends[3]);
            let given = Given { clone: &[Path::new("/clone")], hosts: &[] };
            let taken = allow_refusal(&rule, &given).is_none();
            if taken {
                proptest::prop_assert_eq!(&rule, &format!("{tool}({pattern})"));
                proptest::prop_assert!(tool.bytes().all(|b| b.is_ascii_alphabetic()), "{:?}", tool);
            }
            let mut normal: Vec<&str> = Vec::new();
            for s in pattern[2..].split('/') {
                match s {
                    "" | "." => {}
                    ".." => {
                        normal.pop();
                    }
                    s => normal.push(s),
                }
            }
            if taken {
                proptest::prop_assert_eq!(normal.first(), Some(&"clone"), "{}", pattern);
                // Nothing in it a matcher could read as a way out, and the folder is the clone's.
                let plain = !pattern.contains(['\\', '{']) && !pattern.contains("..");
                proptest::prop_assert!(plain, "{}", pattern);
                // Only the clone's folder as a whole: never part of it, nor a glob over parts.
                let whole = ["//clone", "//clone/", "//clone/**"].contains(&pattern.as_str());
                proptest::prop_assert!(whole, "{}", pattern);
            }
        }
    }

    #[test]
    fn what_keeps_to_the_clone_starts() {
        for text in [
            "{}",
            r#"{"permissions":{"allow":["Bash(ls)","Read(~/x)","EditorX","WebFetch(domain:github.com)"]}}"#,
            r#"{"permissions":{"defaultMode":"acceptEdits"},"env":{"PATH":"/usr/bin","FOO":"1"}}"#,
            r#"{"sandbox":{"excludedCommands":[],"network":{"allowedDomains":[]}}}"#,
            r#"{"sandbox":{"filesystem":{"denyRead":["~/x"],"denyWrite":["/y"]}}}"#,
            r#"{"sandbox":{"enabled":true,"autoAllowBashIfSandboxed":true,"seccomp":null}}"#,
            r#"{"enableAllProjectMcpServers":false,"enabledMcpjsonServers":[]}"#,
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"x"}]}]}}"#,
            r#"{"permissions":{"defaultMode":"dontAsk"}}"#,
            // Edit and Write inside the clone (S1).
            r#"{"permissions":{"allow":["Edit(//clone/**)","Write(//clone/)","Edit(//clone)"]}}"#,
            r#"{"sandbox":{"allowUnsandboxedCommands":false,"enableWeakerNestedSandbox":false}}"#,
        ] {
            for managed in [false, true] {
                assert_eq!(refused(text, managed), None, "{text}");
            }
        }
    }

    #[test]
    fn managed_settings_may_not_turn_a_pin_the_other_way() {
        for (text, named) in [
            (r#"{"sandbox":{"enabled":false}}"#, "sandbox.enabled"),
            (r#"{"sandbox":{"network":{"allowAllUnixSockets":true}}}"#, "allowAllUnixSockets"),
            (r#"{"permissions":{"denyInsteadOfPrompting":false}}"#, "denyInsteadOfPrompting"),
            (r#"{"sandbox":{"failIfUnavailable":false}}"#, "sandbox.failIfUnavailable"),
            (r#"{"sandbox":{"filesystem":{"disabled":true}}}"#, "sandbox.filesystem.disabled"),
            (r#"{"sandbox":{"allowNestedUserNamespaces":true}}"#, "allowNestedUserNamespaces"),
            (r#"{"sandbox":{"enableWeakerNetworkIsolation":true}}"#, "WeakerNetworkIsolation"),
            (r#"{"sandbox":{"network":{"allowLocalBinding":true}}}"#, "allowLocalBinding"),
            (r#"{"sandbox":{"autoAllowBashIfSandboxed":"x"}}"#, "autoAllowBashIfSandboxed"),
            (r#"{"sandbox":{"filesystem":{"disabled":"yes"}}}"#, "filesystem.disabled"),
            // An empty object or list is a value the pin doesn't take.
            (r#"{"sandbox":{"filesystem":{"disabled":{}}}}"#, "filesystem.disabled"),
            (r#"{"sandbox":{"network":{"allowAllUnixSockets":[]}}}"#, "allowAllUnixSockets"),
            (r#"{"permissions":{"denyInsteadOfPrompting":{}}}"#, "denyInsteadOfPrompting"),
            // Null at a pin, or a value that isn't an object where a pin's path goes.
            (r#"{"sandbox":{"enabled":null}}"#, "sandbox.enabled"),
            (r#"{"sandbox":false}"#, "sets sandbox, "),
            (r#"{"sandbox":{"network":[]}}"#, "sets sandbox.network, "),
            (r#"{"permissions":null}"#, "sets permissions, "),
        ] {
            let why = refused(text, true).unwrap_or_else(|| panic!("taken: {text}"));
            assert!(why.contains(named) && why.starts_with(MANAGED_FILE), "{why}");
            // The user's own lose to `--settings`.
            assert_eq!(refused(text, false), None, "{text}");
        }
        assert_eq!(refused(r#"{"sandbox":{"enabled":true}}"#, true), None);
        // Those S1 lists refuse in the user's file too; null there is the default.
        let empty = r#"{"sandbox":{"allowUnsandboxedCommands":{}}}"#;
        for managed in [false, true] {
            assert!(
                refused(empty, managed).is_some_and(|w| w.contains("allowUnsandboxedCommands"))
            );
        }
        assert_eq!(refused(r#"{"sandbox":{"allowUnsandboxedCommands":null}}"#, false), None);
        // A user's file may set strictAllowlist only as taskman pins it.
        assert_eq!(refused(r#"{"sandbox":{"network":{"strictAllowlist":true}}}"#, false), None);
        assert_eq!(refused(r#"{"sandbox":{"network":{"strictAllowlist":true}}}"#, true), None);
    }

    /// Every pin the launch is built from (`PINNED`, `ENV_PINNED`), set otherwise in a managed
    /// file, refuses the start, naming the file and the key; set as taskman pins it, it doesn't.
    /// A pinned variable in the user's own `env` loses to `--settings`, which sets it too.
    #[test]
    fn every_pin_set_otherwise_in_managed_settings_refuses_naming_it() {
        for (path, pin) in PINNED {
            let other = match pin {
                Pin::Bool(b) => Value::Bool(!b),
                Pin::Text(t, _) => Value::String(format!("not-{t}")),
            };
            let nest = |value: Value| {
                let one = |k: &str, v| Value::Object(serde_json::Map::from_iter([(k.into(), v)]));
                path.iter().rev().fold(value, |v, k| one(k, v)).to_string()
            };
            let key = path.join(".");
            let why = refused(&nest(other), true).unwrap_or_else(|| panic!("taken: {key}"));
            assert!(why.starts_with(MANAGED_FILE), "{why}");
            assert!(why.contains(&format!("sets {key}")), "{why}");
            assert_eq!(refused(&nest(pin.json()), true), None, "{key}");
            if let Pin::Text(_, also) = pin {
                for v in also {
                    assert_eq!(refused(&nest(Value::String((*v).into())), true), None, "{key}");
                }
            }
        }
        for (name, value) in ENV_PINNED {
            let env = |v: &str| serde_json::json!({ "env": { name: v } }).to_string();
            let other = env(if value == "1" { "0" } else { "true" });
            let why = refused(&other, true).unwrap_or_else(|| panic!("taken: env.{name}"));
            assert!(why.starts_with(MANAGED_FILE), "{why}");
            assert!(why.contains(&format!("sets env.{name}")), "{why}");
            // The git one refuses in any file, whatever its value.
            if name != super::super::launch::NO_GIT_STATUS.0 {
                assert_eq!(refused(&env(value), true), None, "env.{name}");
                assert_eq!(refused(&other, false), None, "the user's env.{name}");
            }
        }
    }

    #[test]
    fn an_env_refusal_names_the_entry_and_why() {
        let why = refused(r#"{"env":{"PATH":"/usr/bin:$PATH"}}"#, false).unwrap();
        assert!(why.contains("where $PATH is relative"), "{why}");
        let why = refused(r#"{"env":{"PATH":"/usr/bin:/clone/bin"}}"#, false).unwrap();
        assert!(why.contains("where /clone/bin is in a folder the session can write"), "{why}");
    }

    #[test]
    fn a_file_that_cant_be_read_refuses_and_one_that_isnt_there_doesnt() {
        let seen = Seen::default();
        let w = Writable(&[]);
        let given = Given { clone: &[], hosts: &[] };
        let gone = File { path: MANAGED_FILE.into(), managed: true, text: Ok(None) };
        assert_eq!(refusal(&[gone], &seen, &w, &given), None);
        let denied = File {
            path: MANAGED_FILE.into(),
            managed: true,
            text: Err("permission denied".into()),
        };
        let why = refusal(&[denied], &seen, &w, &given).unwrap();
        let said = format!("{MANAGED_FILE} can't be read (permission denied)");
        assert!(why.starts_with(&said), "{why}");
        assert!(
            why.ends_with(
                "ask whoever manages Claude Code on this computer, or turn Sandbox \
                               off for this project"
            ),
            "{why}"
        );
        for bad in ["{", "[]", "1"] {
            let why = refused(bad, false).unwrap();
            assert!(why.contains("can't be read"), "{bad}: {why}");
            assert!(why.ends_with(": fix or remove the file named"), "{bad}: {why}");
        }
    }

    #[test]
    fn a_clones_entry_in_the_clis_own_file_refuses_with_its_servers_or_approvals() {
        let path = Path::new("/home/tester/.claude.json");
        let clone = [Path::new("/work/clones/ENG-52"), Path::new("/real/clones/ENG-52")];
        let judged = |text: &str| claude_json_refusal(path, &Ok(Some(text.into())), &clone);
        for (text, said) in [
            (
                r#"{"projects":{"/work/clones/ENG-52":{"mcpServers":{"db":{"command":"x"}}}}}"#,
                "MCP servers of its own (db)",
            ),
            (
                r#"{"projects":{"/real/clones/ENG-52":{"mcpServers":{"db":{}}}}}"#,
                "claude mcp remove --scope local NAME",
            ),
            (
                r#"{"projects":{"/work/clones/ENG-52":{"enabledMcpjsonServers":["x"]}}}"#,
                "claude mcp reset-project-choices",
            ),
            (
                r#"{"projects":{"/work/clones/ENG-52":{"enableAllProjectMcpServers":true}}}"#,
                "claude mcp reset-project-choices",
            ),
            ("{", "isn't valid JSON"),
        ] {
            let why = judged(text).unwrap_or_else(|| panic!("taken: {text}"));
            assert!(why.contains(said) && why.starts_with("~/.claude.json "), "{why}");
        }
        for text in [
            "{}",
            r#"{"projects":{"/work/clones/ENG-52":{"hasTrustDialogAccepted":true,"mcpServers":{},"disabledMcpjsonServers":["x"],"enabledMcpjsonServers":[]}}}"#,
            r#"{"projects":{"/work/other":{"mcpServers":{"db":{}}}},"mcpServers":{"mine":{}}}"#,
        ] {
            assert_eq!(judged(text), None, "{text}");
        }
        assert_eq!(claude_json_refusal(path, &Ok(None), &clone), None);
        let why = claude_json_refusal(path, &Err("denied".into()), &clone).unwrap();
        assert!(why.contains("can't be read (denied)") && why.ends_with("for this project"));
        let big = claude_json_refusal(path, &Err("it's over 64 MiB".into()), &clone).unwrap();
        assert!(big.contains("over 64 MiB, too big") && big.contains("\"projects\""), "{big}");
    }

    #[test]
    fn reads_only_plain_files_within_the_cap() {
        let dir = crate::store::scratch::dir().join("read-capped");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_capped(&dir.join("gone"), 10), Ok(None));
        std::fs::write(dir.join("small"), "{}").unwrap();
        assert_eq!(read_capped(&dir.join("small"), 10), Ok(Some("{}".into())));
        std::fs::write(dir.join("big"), "x".repeat(11)).unwrap();
        assert!(read_capped(&dir.join("big"), 10).is_err());
        assert!(read_capped(&dir, 10).is_err(), "a folder");
        let fifo = std::ffi::CString::new(dir.join("fifo").into_os_string().into_vec()).unwrap();
        // SAFETY: mkfifo with a valid, NUL-terminated path; it reads no other memory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(read_capped(&dir.join("fifo"), 10).is_err(), "a pipe is never waited on");
    }

    #[test]
    fn a_drop_in_folder_that_cant_be_listed_refuses() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::store::scratch::dir().join("drop-ins");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(drop_ins(&dir), Ok(Vec::new()), "not there");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("10-a.json"), "{}").unwrap();
        assert_eq!(drop_ins(&dir), Ok(vec![dir.join("10-a.json")]));
        // SAFETY: geteuid reads no memory and can't fail.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root lists a folder whatever its mode");
            return;
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let got = drop_ins(&dir);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let why = got.unwrap_err();
        assert!(why.contains("can't be listed") && why.contains("ask whoever manages"), "{why}");
    }

    #[test]
    fn lists_the_users_and_managed_files_with_json_drop_ins_in_order() {
        let ins =
            vec![PathBuf::from("/d/20-b.json"), PathBuf::from("/d/x.txt"), "/d/10-a.json".into()];
        let policies = [(PathBuf::from(POLICY), ins), (PathBuf::from("/p"), Vec::new())];
        let files = files(Path::new("/home/tester/.claude"), &policies);
        let shown: Vec<(String, bool)> =
            files.iter().map(|(p, m)| (p.display().to_string(), *m)).collect();
        assert_eq!(
            shown,
            [
                ("/home/tester/.claude/settings.json".into(), false),
                (MANAGED_FILE.into(), true),
                ("/d/10-a.json".into(), true),
                ("/d/20-b.json".into(), true),
                ("/p/managed-settings.json".into(), true),
                (DESKTOP_MANAGED.into(), true),
            ]
        );
    }

    #[test]
    fn the_policy_folder_the_environment_names_is_read_too() {
        let env = |v: &str| vec![(POLICY_VAR.into(), v.into())];
        assert_eq!(policy_folders(&[]), Ok(vec![PathBuf::from(POLICY)]));
        assert_eq!(policy_folders(&env("")), Ok(vec![PathBuf::from(POLICY)]));
        assert_eq!(policy_folders(&env("/etc/claude-code")), Ok(vec![PathBuf::from(POLICY)]));
        let both = vec![PathBuf::from(POLICY), PathBuf::from("/opt/policy")];
        assert_eq!(policy_folders(&env("/opt/policy")), Ok(both));
        let why = policy_folders(&env("policy")).unwrap_err();
        assert!(why.contains("isn't an absolute path") && why.contains("unset it"), "{why}");
    }
}
