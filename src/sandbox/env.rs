//! The environment of a sandboxed session (docs/design.md, "Sandboxed sessions"): the CLI and
//! everything it starts outside the sandbox (its hooks, its own git, bubblewrap and socat) find
//! programs and libraries through it, so nothing in it may lead to a folder the session can write
//! (the write list). Pure: the folders it names are looked at once, by the preflight's thread
//! (`Seen`), and the rules here only read what was seen.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Lists of folders a program is looked up in: an entry that's empty or relative (the folder a
/// command runs in, the session's own), inside the write list, or not there now (one made later
/// could be in a writable folder) is dropped, and the rest kept in their order.
pub const FOLDER_LISTS: [&str; 4] = ["PATH", "LD_LIBRARY_PATH", "NODE_PATH", "GCONV_PATH"];

/// Libraries the loader puts into every program: an entry that would load from a writable folder
/// refuses the start rather than being dropped, as dropping a library the user preloads would
/// change their setup without a word.
pub const PRELOADS: [&str; 2] = ["LD_PRELOAD", "LD_AUDIT"];

/// Single paths a program loads code or configuration from: OpenSSL's configuration (which can
/// load engines into the CLI, git and curl), the file every non-interactive bash sources, the
/// folder git runs its helpers from, the folder zsh reads its startup files from (`.zshenv`, for
/// every zsh) and the file a POSIX shell sources. Judged as a preload's entry is, and a bare name
/// too, which is relative.
pub const LOADED_PATHS: [&str; 5] = ["OPENSSL_CONF", "BASH_ENV", "GIT_EXEC_PATH", "ZDOTDIR", "ENV"];

/// Folders the CLI loads plugins or modules from, which run on the host: each entry judged as a
/// loaded path is. Taken apart at colons and commas, so a list in either form is judged entry by
/// entry, and anything else is judged whole (and refuses, not being there).
pub const LOADED_FOLDERS: [&str; 4] = [
    "CLAUDE_CODE_PLUGIN_DIRS",
    "CLAUDE_CODE_PLUGIN_CACHE_DIR",
    "CLAUDE_CODE_PLUGIN_SEED_DIR",
    "CLAUDE_DEV_MODS_DIR",
];

/// The shells the CLI runs commands and its shell snapshot with, on the host: judged as a loaded
/// path, but for a bare name, which is found through `PATH` (filtered).
pub const SHELLS: [&str; 2] = ["SHELL", "CLAUDE_CODE_SHELL"];

/// Command lines the CLI puts before what it runs, in a shell's command line: the program as a
/// shell's; each other word an option (`-x`, or `--opt=VALUE` with VALUE an absolute path judged as
/// a loaded path where it has a `/`), or an absolute path judged so. A bare word could be a script
/// in the folder the command runs in, and a word with a character outside `PREFIX_BYTES` could be
/// more than a word to the shell, so both refuse.
pub const PREFIXES: [&str; 2] = ["CLAUDE_CODE_SHELL_PREFIX", "CLAUDE_CODE_PROCESS_WRAPPER"];

/// Options of a `PREFIXES` program whose value names code to load, judged as a path even without
/// a `/` (`--require=x` is found through the clone's `node_modules`, `-I.` is the folder the
/// command runs in): node's and bun's, perl's and ruby's. Their value given as the next word is
/// judged as any word is. Other options' values are judged only with a `/` in them: taskman can't
/// know every program's options.
const FILE_OPTIONS: [&str; 7] =
    ["--require", "-r", "--import", "--loader", "--preload", "-I", "-M"];

/// The characters a word of `PREFIXES` may hold, besides letters and digits: none a shell reads
/// as anything but part of a word.
const PREFIX_BYTES: &[u8] = b"._=:,+@%/-";

/// Options for the runtimes the CLI and its tools run on (Node; Bun, which the CLI is built with),
/// which can load code into them in many ways (`--require`, `--import`, `--preload`,
/// `--env-file`, `--openssl-config`, a config file). Only the options known to load nothing pass
/// (`RUNTIME_FLAGS`): anything else refuses the start, naming it.
pub const RUNTIME_OPTIONS: [&str; 2] = ["NODE_OPTIONS", "BUN_OPTIONS"];

/// The options `RUNTIME_OPTIONS` may hold, each with whether it takes a value: limits, warnings,
/// certificates from the system's stores, and network defaults.
const RUNTIME_FLAGS: [(&str, bool); 28] = [
    ("--max-old-space-size", true),
    ("--max-semi-space-size", true),
    ("--stack-trace-limit", true),
    ("--max-http-header-size", true),
    ("--no-warnings", false),
    ("--no-deprecation", false),
    ("--disable-warning", true),
    ("--trace-warnings", false),
    ("--trace-deprecation", false),
    ("--throw-deprecation", false),
    ("--pending-deprecation", false),
    ("--trace-uncaught", false),
    ("--enable-source-maps", false),
    ("--unhandled-rejections", true),
    ("--dns-result-order", true),
    ("--use-openssl-ca", false),
    ("--use-bundled-ca", false),
    ("--use-system-ca", false),
    ("--tls-min-v1.2", false),
    ("--tls-min-v1.3", false),
    ("--tls-max-v1.2", false),
    ("--tls-max-v1.3", false),
    ("--network-family-autoselection", false),
    ("--no-network-family-autoselection", false),
    ("--network-family-autoselection-attempt-timeout", true),
    ("--title", true),
    ("--smol", false),
    ("--silent", false),
];

/// What the preflight saw of the folders the environment names: for each, where it leads, or
/// None when it isn't there. Gathered once (`Seen::look`), off the UI thread.
#[derive(Debug, Default, Clone)]
pub struct Seen {
    real: HashMap<PathBuf, Option<PathBuf>>,
}

impl Seen {
    /// Looks at each of `paths`: where it leads (`canonicalize`), or None.
    pub fn look<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Seen {
        let real = paths.into_iter().map(|p| (p.to_path_buf(), std::fs::canonicalize(p).ok()));
        Seen { real: real.collect() }
    }

    /// `look`, from what's given.
    #[cfg(test)]
    pub fn from(real: impl IntoIterator<Item = (PathBuf, Option<PathBuf>)>) -> Seen {
        Seen { real: real.into_iter().collect() }
    }

    /// Notes that `p` leads to `real`.
    #[cfg(test)]
    pub fn insert(&mut self, p: impl Into<PathBuf>, real: Option<PathBuf>) {
        self.real.insert(p.into(), real);
    }

    /// Where `p` leads; None when it isn't there, or wasn't looked at.
    pub fn real(&self, p: &Path) -> Option<&Path> {
        self.real.get(p)?.as_deref()
    }
}

/// The write list, as `sandbox::writable` gives it: folders as written and resolved.
pub struct Writable<'a>(pub &'a [PathBuf]);

impl Writable<'_> {
    /// Whether `p`, as written or where it leads (`real`), is inside a folder of the list.
    pub(super) fn holds(&self, p: &Path, real: Option<&Path>) -> bool {
        self.0.iter().any(|w| p.starts_with(w) || real.is_some_and(|r| r.starts_with(w)))
    }
}

/// Why an entry of a folder list is dropped, or a preload refuses; None for one that's kept.
fn unsafe_folder(entry: &Path, seen: &Seen, writable: &Writable) -> Option<&'static str> {
    if entry.as_os_str().is_empty() {
        return Some("empty, so the folder the command runs in");
    }
    if !entry.is_absolute() {
        return Some("relative, so in the folder the command runs in");
    }
    let real = seen.real(entry);
    if writable.holds(entry, real) {
        return Some("in a folder the session can write");
    }
    if real.is_none() {
        return Some("not there now, so it could be made in one the session can write");
    }
    None
}

/// The paths the environment `env` names that the rules look at, for `Seen::look`.
pub fn named(env: &[(OsString, OsString)]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (name, value) in env {
        let name = name.to_str().unwrap_or_default();
        if FOLDER_LISTS.contains(&name) {
            out.extend(std::env::split_paths(value).filter(|p| p.is_absolute()));
        } else if PRELOADS.contains(&name) {
            out.extend(preload_entries(value).map(PathBuf::from).filter(|p| p.is_absolute()));
        } else if let Some(Ok(entries)) = loaded(name, value) {
            out.extend(
                entries.into_iter().map(|(e, _)| PathBuf::from(e)).filter(|p| p.is_absolute()),
            );
        }
    }
    out
}

/// What's kept of a folder list that lost entries (`judge`), with the first entry it lost and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Filtered {
    pub value: OsString,
    pub dropped: PathBuf,
    pub why: &'static str,
}

/// What the rules make of variable `name` set to `value`: Ok(None) to keep it as it is, Ok(Some)
/// with what's kept of a folder list, Err with why it refuses the start. A variable the rules
/// don't name is kept.
pub fn judge(
    name: &OsStr,
    value: &OsStr,
    seen: &Seen,
    writable: &Writable,
) -> Result<Option<Filtered>, String> {
    let shown = crate::untrusted::line(&name.to_string_lossy()).to_string();
    let name = name.to_str().unwrap_or_default();
    if FOLDER_LISTS.contains(&name) {
        let all: Vec<PathBuf> = std::env::split_paths(value).collect();
        let judged: Vec<(&PathBuf, Option<&'static str>)> =
            all.iter().map(|e| (e, unsafe_folder(e, seen, writable))).collect();
        let Some((dropped, why)) = judged.iter().find_map(|(e, why)| Some((*e, (*why)?))) else {
            return Ok(None);
        };
        let kept: Vec<&PathBuf> =
            (judged.iter()).filter(|(_, why)| why.is_none()).map(|(e, _)| *e).collect();
        // With no PATH, nothing would be found, and the start would fail later saying less.
        if name == "PATH" && kept.is_empty() {
            return Err(format!(
                "PATH holds no folder a sandboxed session's programs can be found in: {}",
                entry_why(dropped, why)
            ));
        }
        let joined = std::env::join_paths(kept).map_err(|e| format!("{shown}: {e}"))?;
        return Ok(Some(Filtered { value: joined, dropped: dropped.clone(), why }));
    }
    if PRELOADS.contains(&name) {
        for entry in preload_entries(value) {
            // A bare name is looked up through the library path, which is filtered, and the
            // system's folders.
            if !entry.as_bytes().contains(&b'/') {
                continue;
            }
            if let Some(why) = unsafe_folder(Path::new(entry), seen, writable) {
                return Err(refusal(&shown, entry, why));
            }
        }
        return Ok(None);
    }
    if let Some(entries) = loaded(name, value) {
        for (entry, bare) in entries.map_err(|why| format!("{shown} has {why}"))? {
            if bare && !entry.as_bytes().contains(&b'/') {
                continue;
            }
            if let Some(why) = unsafe_folder(Path::new(entry), seen, writable) {
                return Err(refusal(&shown, entry, why));
            }
        }
        return Ok(None);
    }
    if RUNTIME_OPTIONS.contains(&name) {
        return match runtime_refusal(value) {
            Some(word) => Err(format!(
                "{shown} has {word}, which taskman can't tell loads nothing into the CLI"
            )),
            None => Ok(None),
        };
    }
    Ok(None)
}

/// The paths variable `name` set to `value` names that are judged as loaded paths, each with
/// whether a bare name may stand for one (found through `PATH`): `LOADED_PATHS`,
/// `LOADED_FOLDERS`, `SHELLS` and `PREFIXES`. None for any other variable; Err with what can't be
/// taken apart. Empty, a value names nothing to load.
fn loaded<'a>(name: &str, value: &'a OsStr) -> Option<Result<Vec<(&'a OsStr, bool)>, String>> {
    let bytes = value.as_bytes();
    let whole = || if bytes.is_empty() { vec![] } else { vec![(value, false)] };
    if LOADED_PATHS.contains(&name) {
        return Some(Ok(whole()));
    }
    if SHELLS.contains(&name) {
        return Some(Ok(whole().into_iter().map(|(e, _)| (e, true)).collect()));
    }
    if LOADED_FOLDERS.contains(&name) {
        let parts = bytes.split(|b| *b == b':' || *b == b',').filter(|e| !e.is_empty());
        return Some(Ok(parts.map(|e| (OsStr::from_bytes(e), false)).collect()));
    }
    if !PREFIXES.contains(&name) {
        return None;
    }
    let words: Vec<&[u8]> =
        bytes.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty()).collect();
    let odd = |w: &&&[u8]| !w.iter().all(|b| b.is_ascii_alphanumeric() || PREFIX_BYTES.contains(b));
    if let Some(word) = words.iter().find(odd) {
        let word = crate::untrusted::line(&String::from_utf8_lossy(word)).to_string();
        return Some(Err(format!(
            "\"{word}\", with a character a shell could read as more than a word (a word there \
             holds only letters, digits and . _ = : , + @ % / -)"
        )));
    }
    // A shell takes `NAME=VALUE` before the program as a variable for it (`BASH_ENV=.x bash`).
    if words.first().is_some_and(|w| w.contains(&b'=')) {
        let word = crate::untrusted::line(&String::from_utf8_lossy(words[0])).to_string();
        return Some(Err(format!(
            "\"{word}\", which a shell takes as a variable for the program after it, not as the \
             program"
        )));
    }
    let mut out: Vec<(&OsStr, bool)> = Vec::new();
    for (i, word) in words.into_iter().enumerate() {
        if i == 0 {
            out.push((OsStr::from_bytes(word), true));
        } else if word.starts_with(b"-") {
            // An option's value, where it's a path or names a file to load (`FILE_OPTIONS`).
            let (option, value) = match word.iter().position(|b| *b == b'=') {
                Some(at) => (&word[..at], Some(&word[at + 1..])),
                None => match FILE_OPTIONS
                    .iter()
                    .find(|o| o.len() == 2 && word.starts_with(o.as_bytes()))
                {
                    Some(o) if word.len() > 2 => (o.as_bytes(), Some(&word[2..])),
                    _ => (word, None),
                },
            };
            let loads = FILE_OPTIONS.iter().any(|o| o.as_bytes() == option);
            match value {
                Some(v) if loads || v.contains(&b'/') => out.push((OsStr::from_bytes(v), false)),
                Some(_) => {}
                None if word.contains(&b'/') => out.push((OsStr::from_bytes(word), false)),
                None => {}
            }
        } else {
            out.push((OsStr::from_bytes(word), false));
        }
    }
    Some(Ok(out))
}

/// "PATH entry: why", for a message.
pub fn entry_why(entry: &Path, why: &str) -> String {
    let shown = if entry.as_os_str().is_empty() {
        "an empty entry".to_string()
    } else {
        crate::untrusted::path(entry).to_string()
    };
    format!("{shown} is {why}")
}

/// Why a start is refused over `entry` of variable `name`.
fn refusal(name: &str, entry: &OsStr, why: &str) -> String {
    let entry = crate::untrusted::line(&entry.to_string_lossy()).to_string();
    format!(
        "{name} names {entry}, which is {why}: a sandboxed session's programs would load it \
         outside the sandbox"
    )
}

/// The entries of an `LD_PRELOAD` or `LD_AUDIT` value: separated by colons, and for
/// `LD_PRELOAD` by spaces too, as the loader reads them (ld.so(8)).
fn preload_entries(value: &OsStr) -> impl Iterator<Item = &OsStr> {
    value
        .as_bytes()
        .split(|b| *b == b':' || *b == b' ' || *b == b'\t')
        .filter(|e| !e.is_empty())
        .map(OsStr::from_bytes)
}

/// The first part of a runtime's options value (`RUNTIME_OPTIONS`) that isn't an option of
/// `RUNTIME_FLAGS`, given its plain value inline (`--flag=value`) where it takes one, as it would
/// be shown; None when every part is. A value with
/// quotes or a backslash refuses whole: Node reads those inside a word too (`--req"uire"`), and
/// taskman doesn't take them apart as it does. Node takes `_` for `-` in an option's name.
fn runtime_refusal(value: &OsStr) -> Option<String> {
    let shown = |w: &str| format!("\"{}\"", crate::untrusted::line(w));
    let Some(text) = value.to_str() else { return Some("text that isn't UTF-8".into()) };
    if text.contains(['"', '\'', '\\']) {
        return Some("quotes or a backslash".into());
    }
    let plain = |v: &str| {
        !v.is_empty()
            && !v.starts_with('-')
            && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:,".contains(&b))
    };
    for word in text.split_ascii_whitespace() {
        let (flag, inline) = word.split_once('=').map_or((word, None), |(f, v)| (f, Some(v)));
        let folded = flag.replace('_', "-");
        let Some((_, takes)) = RUNTIME_FLAGS.iter().find(|(f, _)| *f == folded) else {
            return Some(shown(word));
        };
        let value = match (takes, inline) {
            (false, None) => continue,
            (false, Some(_)) => return Some(shown(word)),
            (true, Some(v)) => v,
            // A value as a word of its own could be taken for a file to run (Bun takes a word
            // that isn't an option for its entry file), so only `--flag=value`.
            (true, None) => return Some(format!("{} without =VALUE", shown(word))),
        };
        if !plain(value) {
            return Some(shown(word));
        }
    }
    None
}

/// git's configuration that runs a program on a read-only command, pinned for the CLI's own git on
/// the host, which reads the clone's `.git/config` (docs/design.md; git-config(1)), with values
/// that keep the session's own git working in the sandbox: the fsmonitor hook, signature checks
/// and the programs that verify them, and the pager.
pub const GIT_PINS: [(&str, &str); 7] = [
    ("core.fsmonitor", "false"),
    ("log.showSignature", "false"),
    ("gpg.program", "false"),
    ("gpg.openpgp.program", "false"),
    ("gpg.ssh.program", "false"),
    ("gpg.x509.program", "false"),
    ("core.pager", "cat"),
];

/// Set beside the pins: git takes no optional lock, so a read-only command such as `git status`
/// doesn't write the index, and a `post-index-change` hook a clone's `core.hooksPath` names doesn't
/// run on it. `core.hooksPath` itself isn't pinned, so a project's own hooks still run on commits.
pub const GIT_NO_LOCKS: (&str, &str) = ("GIT_OPTIONAL_LOCKS", "0");

/// Variables that set git's configuration over every file, which a session's environment would
/// put over the pins: `GIT_CONFIG_PARAMETERS` (what `git -c` passes on) is read after
/// `GIT_CONFIG_COUNT`'s pairs, so it's taken out (`git_pins`); a settings file's `env` block, which
/// the CLI applies after taskman's environment, refuses the start when it sets any of them
/// (`overrides_pins`).
const GIT_CONFIG_VARS: [&str; 2] = ["GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS"];

/// Whether variable `name` would put git's configuration over the pins (`GIT_CONFIG_VARS`, and a
/// `GIT_CONFIG_KEY_n` or `GIT_CONFIG_VALUE_n`), or undo `GIT_NO_LOCKS`.
pub fn overrides_pins(name: &str) -> bool {
    GIT_CONFIG_VARS.contains(&name)
        || name == GIT_NO_LOCKS.0
        || name.starts_with("GIT_CONFIG_KEY_")
        || name.starts_with("GIT_CONFIG_VALUE_")
}

/// The variables that set the pins (`GIT_PINS`) in an environment `env`: its own
/// `GIT_CONFIG_COUNT` pairs kept first, the pins after them, which git reads later, so they win.
/// Each entry is a variable to set, or with None to take out (`GIT_CONFIG_PARAMETERS`). Err when
/// its `GIT_CONFIG_COUNT` isn't a number, which git refuses too.
pub fn git_pins(env: &[(OsString, OsString)]) -> Result<Vec<(OsString, Option<OsString>)>, String> {
    let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    let theirs = match get("GIT_CONFIG_COUNT") {
        None => 0,
        Some(v) => v.to_str().and_then(|v| v.parse::<usize>().ok()).ok_or_else(|| {
            let shown = crate::untrusted::line(&v.to_string_lossy()).to_string();
            format!("GIT_CONFIG_COUNT is {shown}, which isn't a number: git refuses it too")
        })?,
    };
    let mut out: Vec<(OsString, Option<OsString>)> = vec![
        ("GIT_CONFIG_PARAMETERS".into(), None),
        ("GIT_CONFIG_COUNT".into(), Some((theirs + GIT_PINS.len()).to_string().into())),
    ];
    for (i, (key, value)) in GIT_PINS.iter().enumerate() {
        let n = theirs + i;
        out.push((format!("GIT_CONFIG_KEY_{n}").into(), Some((*key).into())));
        out.push((format!("GIT_CONFIG_VALUE_{n}").into(), Some((*value).into())));
    }
    Ok(out)
}

/// How the preflight asks git whether it honours `GIT_CONFIG_COUNT` (git 2.31 and later): it runs
/// `git config --get` of `PROBE.0` with this environment, which answers `PROBE.1` only then. A
/// check of the feature, never of git's version.
pub const PROBE: (&str, &str) = ("taskman.pinned", "yes");

/// The environment that sets `PROBE` for the probe's git.
pub fn probe_env() -> [(&'static str, &'static str); 3] {
    [("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", PROBE.0), ("GIT_CONFIG_VALUE_0", PROBE.1)]
}

/// Whether the probe's git answered `stdout` as one that honours the pins does.
pub fn honours(stdout: &[u8]) -> bool {
    stdout.trim_ascii() == PROBE.1.as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// `/clone` and `/tmp/s` writable; `/usr/lib`, `/usr/bin`, `/opt/lib/x.so`, `/clone/bin` and a
    /// link `/home/u/bin` to `/clone/bin` there.
    fn world() -> (Seen, Vec<PathBuf>) {
        let there = |p: &str| (PathBuf::from(p), Some(PathBuf::from(p)));
        let seen = Seen::from([
            there("/usr/lib"),
            there("/usr/bin"),
            there("/opt/lib/x.so"),
            there("/clone/bin"),
            there("/clone/lib.so"),
            (PathBuf::from("/home/u/bin"), Some(PathBuf::from("/clone/bin"))),
            (PathBuf::from("/gone"), None),
        ]);
        (seen, vec![PathBuf::from("/clone"), PathBuf::from("/tmp/s")])
    }

    fn judged(name: &str, value: &str) -> Result<Option<String>, String> {
        let (seen, w) = world();
        let got = judge(OsStr::new(name), OsStr::new(value), &seen, &Writable(&w))?;
        Ok(got.map(|f| f.value.to_string_lossy().into_owned()))
    }

    #[test]
    fn folder_lists_keep_only_absolute_folders_there_and_outside_the_write_list() {
        for name in FOLDER_LISTS {
            assert_eq!(judged(name, "/usr/bin:/usr/lib"), Ok(None), "{name}");
            let mixed = "/usr/bin::./bin:bin:/clone/bin:/home/u/bin:/gone:/tmp/s/x:/usr/lib";
            assert_eq!(judged(name, mixed), Ok(Some("/usr/bin:/usr/lib".into())), "{name}");
            if name != "PATH" {
                assert_eq!(judged(name, ""), Ok(Some(String::new())), "{name}");
            }
        }
        // What's dropped first is said, with why.
        let (seen, w) = world();
        let got =
            judge(OsStr::new("PATH"), OsStr::new("/usr/bin:./bin:/gone"), &seen, &Writable(&w));
        let f = got.unwrap().unwrap();
        assert_eq!(
            (f.dropped, f.why),
            (PathBuf::from("./bin"), "relative, so in the folder the command runs in")
        );
        // A PATH left with nothing refuses, saying why.
        for bad in ["", "./bin", "/clone/bin:/gone"] {
            let why = judged("PATH", bad).unwrap_err();
            assert!(why.starts_with("PATH holds no folder"), "{why}");
        }
    }

    #[test]
    fn loaded_paths_refuse_what_isnt_an_absolute_path_outside_the_write_list() {
        // Shells' startup files among them: zsh's folder, and a POSIX shell's file.
        for name in ["BASH_ENV", "ZDOTDIR", "ENV"] {
            assert!(judged(name, "./x").is_err(), "{name}");
        }
        for name in LOADED_PATHS {
            assert_eq!(judged(name, "/opt/lib/x.so"), Ok(None), "{name}");
            assert_eq!(judged(name, ""), Ok(None), "{name}");
            for bad in ["x.cnf", "./x", "/clone/lib.so", "/gone", "/home/u/bin"] {
                let why = judged(name, bad).unwrap_err();
                assert!(why.starts_with(&format!("{name} names {bad}")), "{why}");
            }
        }
    }

    #[test]
    fn what_the_cli_loads_plugins_shells_and_wrappers_from_refuses_unless_safe() {
        for name in LOADED_FOLDERS {
            assert_eq!(judged(name, ""), Ok(None), "{name}");
            assert_eq!(judged(name, "/usr/lib:/opt/lib/x.so,/usr/bin"), Ok(None), "{name}");
            for bad in ["plugins", "/usr/lib:./p", "/usr/lib,/clone/bin", "/gone", "/home/u/bin"] {
                assert!(judged(name, bad).unwrap_err().starts_with(&format!("{name} names ")));
            }
        }
        for name in SHELLS {
            for good in ["", "bash", "/usr/bin"] {
                assert_eq!(judged(name, good), Ok(None), "{name}: {good}");
            }
            for bad in ["./bash", "bin/zsh", "/clone/bin", "/gone"] {
                let why = judged(name, bad).unwrap_err();
                assert!(why.starts_with(&format!("{name} names {bad}")), "{why}");
            }
        }
        for name in PREFIXES {
            for good in
                ["", "nice", "nice -n10", "/usr/bin --flag /opt/lib/x.so", "nice --c=/opt/lib/x.so"]
            {
                assert_eq!(judged(name, good), Ok(None), "{name}: {good}");
            }
            for (bad, said) in [
                ("sh wrap.sh", "names wrap.sh"),
                ("/usr/bin ./x", "names ./x"),
                ("/clone/bin -x", "names /clone/bin"),
                ("nice --config=./c", "names ./c"),
                ("nice --config=/clone/bin", "names /clone/bin"),
                ("sh -c 'x'", "has \"'x'\", with a character a shell"),
                ("nice -n$(sh<.x)", "has \"-n$(sh<.x)\", with a character a shell"),
                ("sh<.x;", "has \"sh<.x;\""),
                ("a|b", "has \"a|b\""),
                ("a&", "has \"a&\""),
                ("BASH_ENV=.x /bin/bash", "has \"BASH_ENV=.x\", which a shell takes"),
                ("LD_LIBRARY_PATH=. /usr/bin/nice", "has \"LD_LIBRARY_PATH=.\""),
                ("/usr/bin --require=x", "names x"),
                ("/usr/bin -rx", "names x"),
                ("/usr/bin -I.", "names ."),
                ("/usr/bin -Mx", "names x"),
                ("a\\b", "has \"a\\b\""),
            ] {
                let why = judged(name, bad).unwrap_err();
                assert!(why.starts_with(&format!("{name} {said}")), "{why}");
            }
        }
    }

    #[test]
    fn preloads_refuse_what_would_load_from_a_writable_folder() {
        for name in PRELOADS {
            assert_eq!(judged(name, "/opt/lib/x.so"), Ok(None), "{name}");
            assert_eq!(judged(name, "libfoo.so"), Ok(None), "a bare name: {name}");
            for bad in ["lib/x.so", "./x.so", "/clone/lib.so", "/gone", "/home/u/bin/x.so"] {
                let why = judged(name, &format!("/opt/lib/x.so:{bad}")).unwrap_err();
                assert!(why.starts_with(&format!("{name} names {bad}")), "{why}");
            }
        }
        let why = judged("LD_PRELOAD", "./x.so").unwrap_err();
        assert!(why.contains("relative"), "{why}");
        // LD_PRELOAD takes spaces between entries too.
        assert!(judged("LD_PRELOAD", "/opt/lib/x.so ./y.so").is_err());
    }

    #[test]
    fn runtime_options_pass_only_options_known_to_load_nothing() {
        for name in RUNTIME_OPTIONS {
            for good in [
                "",
                "--max-old-space-size=4096",
                "  --max_old_space_size=8192\t--no-warnings ",
                "--disable-warning=ExperimentalWarning --dns-result-order=ipv4first",
                "--use-system-ca --title=claude",
            ] {
                assert_eq!(judged(name, good), Ok(None), "{name}: {good}");
            }
            for (bad, word) in [
                ("--require /opt/lib/x.js", "\"--require\""),
                ("--max-old-space-size=4096 -r x", "\"-r\""),
                ("--env-file=.env", "\"--env-file=.env\""),
                ("--max-old-space-size", "\"--max-old-space-size\" without =VALUE"),
                // Bun would take 4096 for a file to run, in the folder the command runs in.
                ("--max-old-space-size 4096", "\"--max-old-space-size\" without =VALUE"),
                ("--no-warnings=1", "\"--no-warnings=1\""),
                ("--title -r", "\"--title\" without =VALUE"),
                ("--title=a/b", "\"--title=a/b\""),
                ("\"--require=./x.js\"", "quotes or a backslash"),
                ("--req'uire'=./x", "quotes or a backslash"),
            ] {
                let why = judged(name, bad).unwrap_err();
                assert!(why.starts_with(&format!("{name} has {word}, ")), "{why}");
            }
        }
    }

    #[test]
    fn names_the_paths_the_rules_look_at() {
        let env: Vec<(OsString, OsString)> = [
            ("PATH", "/usr/bin:bin:/clone/bin"),
            ("LD_PRELOAD", "/opt/lib/x.so libc.so"),
            ("NODE_OPTIONS", "-r /opt/a.js --require b.js"),
            ("OPENSSL_CONF", "/etc/ssl/x.cnf"),
            ("BASH_ENV", "relative"),
            ("HOME", "/home/u"),
            ("CLAUDE_CODE_PLUGIN_DIRS", "/opt/p:q,/opt/r"),
            ("SHELL", "/bin/zsh"),
            ("CLAUDE_CODE_PROCESS_WRAPPER", "wrap --x /opt/w.sh"),
        ]
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let named: Vec<String> = named(&env).iter().map(|p| p.display().to_string()).collect();
        let all = [
            "/usr/bin",
            "/clone/bin",
            "/opt/lib/x.so",
            "/etc/ssl/x.cnf",
            "/opt/p",
            "/opt/r",
            "/bin/zsh",
            "/opt/w.sh",
        ];
        assert_eq!(named, all);
    }

    #[test]
    fn pins_come_after_the_environments_own_pairs() {
        let env = |pairs: &[(&str, &str)]| -> Vec<(OsString, OsString)> {
            pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
        };
        let set = |pins: &[(OsString, Option<OsString>)], k: &str| {
            pins.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
        };
        let pins = git_pins(&env(&[])).unwrap();
        assert_eq!(set(&pins, "GIT_CONFIG_COUNT"), Some(Some("7".into())));
        assert_eq!(set(&pins, "GIT_CONFIG_KEY_0"), Some(Some("core.fsmonitor".into())));
        assert_eq!(set(&pins, "GIT_CONFIG_PARAMETERS"), Some(None));
        let pins = git_pins(&env(&[("GIT_CONFIG_COUNT", "2")])).unwrap();
        assert_eq!(set(&pins, "GIT_CONFIG_COUNT"), Some(Some("9".into())));
        assert_eq!(set(&pins, "GIT_CONFIG_KEY_2"), Some(Some("core.fsmonitor".into())));
        assert_eq!(set(&pins, "GIT_CONFIG_VALUE_8"), Some(Some("cat".into())));
        assert_eq!(set(&pins, "GIT_CONFIG_KEY_1"), None, "theirs are left as they are");
        assert!(git_pins(&env(&[("GIT_CONFIG_COUNT", "two")])).is_err());
        // git refuses what isn't the number alone, so taskman doesn't make it one.
        assert!(git_pins(&env(&[("GIT_CONFIG_COUNT", "2 ")])).is_err());
        for name in
            ["GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_3", "GIT_CONFIG_PARAMETERS", "GIT_OPTIONAL_LOCKS"]
        {
            assert!(overrides_pins(name), "{name}");
        }
        assert!(!overrides_pins("GIT_CONFIG_GLOBAL"));
        assert!(honours(b"yes\n") && !honours(b"") && !honours(b"no"));
    }

    /// The pins hold in a real git, over a repository's own configuration, and the probe tells a
    /// git that honours them.
    #[test]
    fn a_real_git_honours_the_pins_over_the_repositorys_configuration() {
        let dir = crate::store::scratch::dir().join("git-pins");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = || {
            let mut cmd = crate::clone::tests::isolated_git();
            cmd.current_dir(&dir);
            cmd
        };
        assert!(git().args(["init", "-q"]).status().unwrap().success());
        assert!(git().args(["config", "gpg.program", "/planted"]).status().unwrap().success());
        let mut cmd = git();
        for (k, v) in git_pins(&[]).unwrap() {
            match v {
                Some(v) => cmd.env(k, v),
                None => cmd.env_remove(k),
            };
        }
        let out = cmd.args(["config", "--get", "gpg.program"]).output().unwrap();
        assert_eq!(out.stdout.trim_ascii(), b"false");
        let out = git().args(["config", "--get", PROBE.0]).envs(probe_env()).output().unwrap();
        assert!(honours(&out.stdout));
    }

    /// Options that load nothing, for the property below.
    fn safe() -> impl Strategy<Value = &'static str> {
        prop_oneof![
            Just("--no-warnings"),
            Just("--max-old-space-size=4096"),
            Just("--max_semi_space_size=64"),
            Just("--use-system-ca"),
            Just("--smol"),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Whatever a folder list holds, what's kept is a subset of its entries, in their order,
        /// each absolute, seen there, and outside the write list.
        #[test]
        fn a_folder_list_keeps_only_safe_entries(
            entries in proptest::collection::vec(
                prop_oneof![
                    Just(""), Just("."), Just("bin"), Just("/usr/bin"), Just("/usr/lib"),
                    Just("/clone/bin"), Just("/home/u/bin"), Just("/gone"), Just("/tmp/s"),
                ],
                0..8,
            )
        ) {
            let value = entries.join(":");
            let (seen, w) = world();
            let safe = |e: &str| e == "/usr/bin" || e == "/usr/lib";
            let kept = match judge(OsStr::new("PATH"), OsStr::new(&value), &seen, &Writable(&w)) {
                Ok(None) => value.clone(),
                Ok(Some(f)) => f.value.to_string_lossy().into_owned(),
                // Refused only when nothing would be left.
                Err(e) => {
                    prop_assert!(!entries.iter().any(|e| safe(e)), "{e}");
                    return Ok(());
                }
            };
            for e in std::env::split_paths(&kept).filter(|_| !kept.is_empty()) {
                prop_assert!(safe(&e.to_string_lossy()), "{kept}");
            }
        }

        /// A word that loads code refuses the start wherever it is among options that don't,
        /// however Node would spell it.
        #[test]
        fn a_loading_option_refuses_wherever_it_is(
            before in proptest::collection::vec(safe(), 0..4),
            after in proptest::collection::vec(safe(), 0..4),
            loading in prop_oneof![
                Just("--require ./x.js"), Just("-r x"), Just("--import=data:,x"),
                Just("--loader=/opt/x.mjs"), Just("--experimental_loader ./x.mjs"),
                Just("--experimental-loader=x"), Just("--env-file=.env"),
                Just("--env-file-if-exists=.env"), Just("--openssl-config=./o.cnf"),
                Just("--experimental-config-file=c.json"),
                Just("--experimental-default-config-file"), Just("--snapshot-blob s.blob"),
                Just("--inspect"), Just("--inspect-brk=0"), Just("--preload ./x.ts"),
                Just("--config=./bunfig.toml"), Just("\"--require=./x.js\""),
                Just("--req\"uire\"=./x"), Just("--require=\\x"),
            ],
        ) {
            let value = before.iter().chain([&loading]).chain(&after).copied().collect::<Vec<_>>();
            for name in RUNTIME_OPTIONS {
                prop_assert!(judged(name, &value.join(" ")).is_err(), "{}", value.join(" "));
            }
        }
    }
}
