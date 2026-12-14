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
/// start.
pub const PINNED: [(&[&str], bool); 6] = [
    (&["sandbox", "enabled"], true),
    // The CLI refuses to start rather than run its commands unsandboxed.
    (&["sandbox", "failIfUnavailable"], true),
    // No retry of a refused command outside the sandbox.
    (&["sandbox", "allowUnsandboxedCommands"], false),
    // A unix socket runs commands outside the sandbox (a tmux server, the user bus).
    (&["sandbox", "network", "allowAllUnixSockets"], false),
    // The weaker sandbox is for running inside a container, and drops what keeps commands apart.
    (&["sandbox", "enableWeakerNestedSandbox"], false),
    // What would ask is refused, and the session carries on.
    (&["permissions", "denyInsteadOfPrompting"], true),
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
        let why = widening(&v)
            .or_else(|| env_refusal(&v, seen, writable))
            .or_else(|| managed_pin(&v, f.managed))?;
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

/// What a settings value `v` sets that lets a sandboxed session out, as "sets …: take it out".
fn widening(v: &Value) -> Option<String> {
    let sb = &v["sandbox"];
    let set = |p: &str, what: &str| Some(format!("sets {p}, {what}: take it out"));
    for port in ["httpProxyPort", "socksProxyPort"] {
        if !sb["network"][port].is_null() {
            return set(
                &format!("sandbox.network.{port}"),
                "which sends the session's commands through your own proxy instead of the \
                 sandbox's, so its list of hosts wouldn't hold",
            );
        }
    }
    let listed = |v: &Value| v.as_array().is_some_and(|a| !a.is_empty());
    if listed(&sb["excludedCommands"]) {
        return set("sandbox.excludedCommands", "whose commands run outside the sandbox");
    }
    if listed(&sb["network"]["allowUnixSockets"]) {
        return set(
            "sandbox.network.allowUnixSockets",
            "and a unix socket can run commands outside the sandbox",
        );
    }
    if listed(&sb["filesystem"]["allowWrite"]) {
        return set(
            "sandbox.filesystem.allowWrite",
            "which lets the session's commands write outside its clone",
        );
    }
    if listed(&v["permissions"]["additionalDirectories"]) {
        return set(
            "permissions.additionalDirectories",
            "which lets the session's file tools work outside its clone",
        );
    }
    let allow =
        v["permissions"]["allow"].as_array().into_iter().flatten().filter_map(Value::as_str);
    if let Some(rule) = allow.into_iter().find(|r| edits_outside(r)) {
        let rule = crate::untrusted::line(rule);
        return Some(format!(
            "allows {rule} in permissions.allow, which lets the session's file tools write \
             outside its clone: take it out, or narrow it to a path inside the clone"
        ));
    }
    if v["permissions"]["defaultMode"].as_str() == Some("bypassPermissions") {
        return set("permissions.defaultMode to bypassPermissions", "which asks nothing");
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

/// A settings `env` value that the environment rules would drop from or refuse, or that would set
/// git's configuration over the pins, as "sets env.NAME …: take it out". The CLI applies these
/// after taskman's environment, and taskman can't change the file.
fn env_refusal(v: &Value, seen: &Seen, writable: &Writable) -> Option<String> {
    for (name, value) in env_of(v) {
        let shown = crate::untrusted::line(&name.to_string_lossy()).to_string();
        if env::overrides_pins(&name.to_string_lossy()) {
            return Some(format!(
                "sets env.{shown}, which would set git's configuration over what keeps the CLI's \
                 own git from running the clone's programs: take it out"
            ));
        }
        match env::judge(&name, &value, seen, writable) {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Some(format!(
                    "sets env.{shown} to a list with a folder the session can write, or one that \
                     isn't there, which its programs would be found in outside the sandbox: take \
                     that folder out"
                ));
            }
            Err(why) => return Some(format!("sets env.{shown}: {why}")),
        }
    }
    None
}

/// A managed setting that sets one taskman pins (`PINNED`) the other way, as "sets …".
fn managed_pin(v: &Value, managed: bool) -> Option<String> {
    if !managed {
        return None;
    }
    PINNED.iter().find_map(|(path, pinned)| {
        let set = path.iter().fold(v, |v, k| &v[*k]).as_bool()?;
        (set != *pinned).then(|| {
            format!(
                "sets {} to {set}, which wins over what taskman sets to hold the session in: take \
                 it out",
                path.join(".")
            )
        })
    })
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
            r#"{"sandbox":{"excludedCommands":[],"network":{"allowedDomains":["x.com"]}}}"#,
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
        ] {
            let why = refused(text, true).unwrap_or_else(|| panic!("taken: {text}"));
            assert!(why.contains(named), "{why}");
            // The user's own lose to `--settings`.
            assert_eq!(refused(text, false), None, "{text}");
        }
        assert_eq!(refused(r#"{"sandbox":{"enabled":true}}"#, true), None);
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
