//! The user's own and managed Claude settings, as a sandboxed session would get them
//! (docs/design.md, "Sandboxed sessions"): it starts with `--setting-sources user`, so the
//! project's own settings aren't loaded, but the user's and the managed ones are, and the CLI
//! merges their lists with what taskman gives it and lets managed settings win over it. A setting
//! there that would widen what the session reaches refuses the start, naming the setting and the
//! file; taskman never writes them. Pure: the files are read once by the preflight's thread
//! (`File`), and the checks here only read what was read.
#![expect(dead_code, reason = "the preflight is what uses it, next")]

use super::env::{self, Seen, Writable};
use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The managed settings file, which every session gets and which wins over `--settings`.
pub const MANAGED: &str = "/etc/claude-code/managed-settings.json";

/// The managed settings' drop-in folder: each `.json` file in it, in name order.
pub const MANAGED_DROP_INS: &str = "/etc/claude-code/managed-settings.d";

/// Settings taskman gives a sandboxed session (`--settings`) whose value holds it in, each by its
/// path and value. The user's own settings can't change them, as `--settings` wins over theirs;
/// managed settings win over `--settings`, so a managed file that sets one otherwise refuses the
/// start. Every other key under `sandbox` refuses it in either (`SANDBOX_NARROWING`).
pub const PINNED: [(&[&str], bool); 12] = [
    (&["sandbox", "enabled"], true),
    // The CLI refuses to start rather than run its commands unsandboxed.
    (&["sandbox", "failIfUnavailable"], true),
    // No retry of a refused command outside the sandbox.
    (&["sandbox", "allowUnsandboxedCommands"], false),
    (&["sandbox", "autoAllowBashIfSandboxed"], true),
    // Every filesystem rule, the CLI's own protections of `.git/hooks` and the like included.
    (&["sandbox", "filesystem", "disabled"], false),
    // Lets commands get around the file deny rules (the CLI's own words).
    (&["sandbox", "allowNestedUserNamespaces"], false),
    // The weaker sandboxes are for running inside a container, and drop what keeps commands
    // apart.
    (&["sandbox", "enableWeakerNestedSandbox"], false),
    (&["sandbox", "enableWeakerNetworkIsolation"], false),
    // A unix socket runs commands outside the sandbox (a tmux server, the user bus).
    (&["sandbox", "network", "allowAllUnixSockets"], false),
    (&["sandbox", "network", "allowLocalBinding"], false),
    // What would ask is refused, and the session carries on.
    (&["permissions", "denyInsteadOfPrompting"], true),
    // The clone's own `.mcp.json` is the session's to write, and its servers would run on the
    // host. `--setting-sources user` doesn't load it at all (code.claude.com/docs/en/mcp, "To keep
    // a server out anyway"); this is a second guard. Not one that holds alone: in a folder the
    // user hasn't trusted, a `true` in any file it honours is enough (settings-reference,
    // `enableAllProjectMcpServers`), so a `true` in theirs refuses the start (`widening`).
    (&["enableAllProjectMcpServers"], false),
];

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

/// A settings file as the preflight's thread read it.
#[derive(Debug, Clone)]
pub struct File {
    pub path: PathBuf,
    /// Managed (`MANAGED`, `MANAGED_DROP_INS`): it wins over `--settings`.
    pub managed: bool,
    /// Its text; Ok(None) when it isn't there, Err with why it couldn't be read.
    pub text: Result<Option<String>, String>,
}

impl File {
    /// Reads `path`.
    pub fn read(path: PathBuf, managed: bool) -> File {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        };
        File { path, managed, text }
    }
}

/// The files in the managed drop-in folder `dir` (`MANAGED_DROP_INS`): none when it isn't there,
/// Err when it is and can't be listed, which refuses the start as an unreadable file does.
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
        "{} can't be listed ({e}), so taskman can't tell what managed settings say: fix it to \
         start sandboxed",
        crate::untrusted::path(dir)
    )
}

/// The settings files a sandboxed session gets: the user's own in Claude Code's folder `home`
/// (`Cli::home`), the managed file and its drop-ins in name order (`drop_ins`, as listed).
pub fn files(home: &Path, drop_ins: &[PathBuf]) -> Vec<(PathBuf, bool)> {
    let mut ins: Vec<PathBuf> =
        drop_ins.iter().filter(|p| p.extension().is_some_and(|x| x == "json")).cloned().collect();
    ins.sort();
    let mut out = vec![(home.join("settings.json"), false), (PathBuf::from(MANAGED), true)];
    out.extend(ins.into_iter().map(|p| (p, true)));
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
pub fn refusal(files: &[File], seen: &Seen, writable: &Writable) -> Option<String> {
    files.iter().find_map(|f| {
        let shown = crate::store::tilde(&f.path);
        let v = match parsed(f) {
            Ok(Some(v)) => v,
            Ok(None) => return None,
            Err(why) => {
                return Some(format!(
                    "{shown} can't be read ({why}), so taskman can't tell what it lets a session \
                     do: fix it, or move it away, to start sandboxed"
                ));
            }
        };
        let why = widening(&v, f.managed).or_else(|| env_refusal(&v, seen, writable))?;
        Some(format!("{shown} {why}, to start sandboxed"))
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

/// Each value under `v` that isn't an object, with its path from `at`; objects are gone into.
fn leaves<'a>(v: &'a Value, at: &mut Vec<String>, out: &mut Vec<(String, &'a Value)>) {
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                at.push(k.clone());
                leaves(v, at, out);
                at.pop();
            }
        }
        _ => out.push((at.join("."), v)),
    }
}

/// What a settings value `v` sets that lets a sandboxed session out, as "sets …: take it out";
/// `managed` for a managed file, which wins over taskman's `--settings` (`PINNED`).
fn widening(v: &Value, managed: bool) -> Option<String> {
    let said = |p: &str, what: &str| Some(format!("sets {p}, {what}: take it out"));
    let pinned = |path: &str, value: &Value| {
        let (_, pin) = PINNED.iter().find(|(p, _)| p.join(".") == path)?;
        Some(!managed || value.is_null() || value.as_bool() == Some(*pin))
    };
    let wins = "which wins over what taskman sets to hold the session in";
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
            why.map_or("which taskman doesn't know to keep a sandboxed session in", |(_, w)| *w),
        );
    }
    for path in ["permissions.denyInsteadOfPrompting", "enableAllProjectMcpServers"] {
        let value = path.split('.').fold(v, |v, k| &v[k]);
        if pinned(path, value) == Some(false) {
            return said(path, wins);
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
    if let Some(rule) = allow.into_iter().find(|r| edits_outside(r)) {
        let rule = crate::untrusted::line(rule);
        return Some(format!(
            "allows {rule} in permissions.allow, which lets the session's file tools write \
             outside its clone: take it out, or narrow it to a path inside the clone"
        ));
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

/// Whether `rule`, a `permissions.allow` rule, lets the file tools write a file outside the clone:
/// `Edit` or `Write` with no path, or a path the CLI resolves outside the folder it runs in (one
/// from the root, `//`, or the settings file's folder, `/`; one from the home folder, `~`; one
/// that climbs out, `..`). A relative pattern is inside: its fixed part is the folder it runs in.
fn edits_outside(rule: &str) -> bool {
    let rule = rule.trim();
    let tools = ["Edit", "Write", "MultiEdit", "NotebookEdit"];
    let Some(rest) = tools.iter().find_map(|t| rule.strip_prefix(t)) else { return false };
    let rest = rest.trim();
    if rest.is_empty() {
        return true;
    }
    let Some(path) = rest.strip_prefix('(').and_then(|r| r.strip_suffix(')')) else {
        // Another tool whose name starts so (`EditorX`): not a file tool's rule.
        return false;
    };
    let path = path.trim();
    path.is_empty()
        || path.starts_with('/')
        || path.starts_with('~')
        || path.split(['/', '\\']).any(|part| part == "..")
}

/// A settings `env` value that the environment rules would drop from or refuse, that would set
/// git's configuration over the pins, or that moves the folders taskman gives a session
/// (`ENV_MOVES`), as "sets env.NAME …: take it out". The CLI applies these after taskman's
/// environment, and taskman can't change the file.
fn env_refusal(v: &Value, seen: &Seen, writable: &Writable) -> Option<String> {
    for (name, value) in env_of(v) {
        let text = name.to_string_lossy();
        let shown = crate::untrusted::line(&text).to_string();
        if env::overrides_pins(&text) {
            return Some(format!(
                "sets env.{shown}, which would set git's configuration over what keeps the CLI's \
                 own git from running the clone's programs: take it out"
            ));
        }
        if ENV_MOVES.contains(&&*text) {
            return Some(format!(
                "sets env.{shown}, which would move a folder taskman gives a sandboxed session \
                 (its temporary folder, its home folder or Claude's own): take it out"
            ));
        }
        match env::judge(&name, &value, seen, writable) {
            Ok(None) => {}
            Ok(Some(f)) => {
                return Some(format!(
                    "sets env.{shown}, where {}, and its programs would be found there outside \
                     the sandbox: take that entry out (the CLI doesn't expand $VARIABLES there)",
                    env::entry_why(&f.dropped, f.why)
                ));
            }
            Err(why) => return Some(format!("sets env.{shown}: {why}")),
        }
    }
    None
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

    fn file(text: &str, managed: bool) -> File {
        let path =
            PathBuf::from(if managed { MANAGED } else { "/home/tester/.claude/settings.json" });
        File { path, managed, text: Ok(Some(text.into())) }
    }

    fn refused(text: &str, managed: bool) -> Option<String> {
        let seen = Seen::from([
            (PathBuf::from("/usr/bin"), Some(PathBuf::from("/usr/bin"))),
            (PathBuf::from("/clone/bin"), Some(PathBuf::from("/clone/bin"))),
        ]);
        let w = vec![PathBuf::from("/clone")];
        refusal(&[file(text, managed)], &seen, &Writable(&w))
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
            (r#"{"env":{"CLAUDE_CONFIG_DIR":"cfg"}}"#, "env.CLAUDE_CONFIG_DIR"),
            (r#"{"env":{"XDG_CONFIG_HOME":"/x"}}"#, "env.XDG_CONFIG_HOME"),
            (r#"{"env":{"BUN_OPTIONS":"--preload ./x.ts"}}"#, "env.BUN_OPTIONS"),
            (r#"{"env":{"OPENSSL_CONF":"./o.cnf"}}"#, "env.OPENSSL_CONF"),
            (r#"{"env":{"BASH_ENV":"/clone/x"}}"#, "env.BASH_ENV"),
            (r#"{"env":{"GIT_EXEC_PATH":"/gone"}}"#, "env.GIT_EXEC_PATH"),
        ] {
            for managed in [false, true] {
                let why = refused(text, managed).unwrap_or_else(|| panic!("taken: {text}"));
                assert!(why.contains(named), "{why}");
                assert!(why.ends_with("to start sandboxed"), "{why}");
            }
        }
    }

    #[test]
    fn what_keeps_to_the_clone_starts() {
        for text in [
            "{}",
            r#"{"permissions":{"allow":["Edit(./src/**)","Edit(src/*.rs)","Bash(ls)","Read(~/x)"]}}"#,
            r#"{"permissions":{"defaultMode":"acceptEdits"},"env":{"PATH":"/usr/bin","FOO":"1"}}"#,
            r#"{"sandbox":{"excludedCommands":[],"network":{"allowedDomains":[]}}}"#,
            r#"{"sandbox":{"filesystem":{"denyRead":["~/x"],"denyWrite":["/y"]}}}"#,
            r#"{"sandbox":{"enabled":true,"autoAllowBashIfSandboxed":true,"seccomp":null}}"#,
            r#"{"enableAllProjectMcpServers":false,"enabledMcpjsonServers":[]}"#,
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"x"}]}]}}"#,
            r#"{"permissions":{"defaultMode":"dontAsk"}}"#,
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
            (r#"{"sandbox":{"allowUnsandboxedCommands":true}}"#, "allowUnsandboxedCommands"),
            (r#"{"sandbox":{"network":{"allowAllUnixSockets":true}}}"#, "allowAllUnixSockets"),
            (r#"{"permissions":{"denyInsteadOfPrompting":false}}"#, "denyInsteadOfPrompting"),
            (r#"{"sandbox":{"failIfUnavailable":false}}"#, "sandbox.failIfUnavailable"),
            (r#"{"sandbox":{"filesystem":{"disabled":true}}}"#, "sandbox.filesystem.disabled"),
            (r#"{"sandbox":{"allowNestedUserNamespaces":true}}"#, "allowNestedUserNamespaces"),
            (r#"{"sandbox":{"enableWeakerNetworkIsolation":true}}"#, "WeakerNetworkIsolation"),
            (r#"{"sandbox":{"network":{"allowLocalBinding":true}}}"#, "allowLocalBinding"),
            (r#"{"sandbox":{"autoAllowBashIfSandboxed":"x"}}"#, "autoAllowBashIfSandboxed"),
            (r#"{"sandbox":{"filesystem":{"disabled":"yes"}}}"#, "filesystem.disabled"),
        ] {
            let why = refused(text, true).unwrap_or_else(|| panic!("taken: {text}"));
            assert!(why.contains(named), "{why}");
            // The user's own lose to `--settings`.
            assert_eq!(refused(text, false), None, "{text}");
        }
        assert_eq!(refused(r#"{"sandbox":{"enabled":true}}"#, true), None);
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
        let gone = File { path: MANAGED.into(), managed: true, text: Ok(None) };
        assert_eq!(refusal(&[gone], &seen, &w), None);
        let denied =
            File { path: MANAGED.into(), managed: true, text: Err("permission denied".into()) };
        let why = refusal(&[denied], &seen, &w).unwrap();
        assert!(why.starts_with(&format!("{MANAGED} can't be read (permission denied)")), "{why}");
        for bad in ["{", "[]", "1"] {
            let why = refused(bad, false).unwrap();
            assert!(why.contains("can't be read"), "{bad}: {why}");
        }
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
        assert!(got.unwrap_err().contains("can't be listed"));
    }

    #[test]
    fn lists_the_users_and_managed_files_with_json_drop_ins_in_order() {
        let ins = [PathBuf::from("/d/20-b.json"), PathBuf::from("/d/x.txt"), "/d/10-a.json".into()];
        let files = files(Path::new("/home/tester/.claude"), &ins);
        let shown: Vec<(String, bool)> =
            files.iter().map(|(p, m)| (p.display().to_string(), *m)).collect();
        assert_eq!(
            shown,
            [
                ("/home/tester/.claude/settings.json".into(), false),
                (MANAGED.into(), true),
                ("/d/10-a.json".into(), true),
                ("/d/20-b.json".into(), true),
            ]
        );
    }
}
