//! The environment of a sandboxed session (docs/design.md, "Sandboxed sessions"): the CLI and
//! everything it starts outside the sandbox (its hooks, its own git, bubblewrap and socat) find
//! programs and libraries through it, so nothing in it may lead to a folder the session can write
//! (the write list). Pure: the folders it names are looked at once, by the preflight's thread
//! (`Seen`), and the rules here only read what was seen.
#![expect(dead_code, reason = "the preflight is what uses it, next")]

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

/// Node's own options, which can load a module into the CLI itself.
pub const NODE_OPTIONS: &str = "NODE_OPTIONS";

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

    /// `look`, from what's given: for tests, and for what was seen another way.
    pub fn from(real: impl IntoIterator<Item = (PathBuf, Option<PathBuf>)>) -> Seen {
        Seen { real: real.into_iter().collect() }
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
    fn holds(&self, p: &Path, real: Option<&Path>) -> bool {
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
        } else if name == NODE_OPTIONS {
            out.extend(node_modules(value).map(PathBuf::from).filter(|p| p.is_absolute()));
        }
    }
    out
}

/// What the rules make of variable `name` set to `value`: Ok(None) to keep it as it is, Ok(Some)
/// with what's kept of a folder list, Err with why it refuses the start. A variable the rules
/// don't name is kept.
pub fn judge(
    name: &OsStr,
    value: &OsStr,
    seen: &Seen,
    writable: &Writable,
) -> Result<Option<OsString>, String> {
    let shown = crate::untrusted::line(&name.to_string_lossy()).to_string();
    let name = name.to_str().unwrap_or_default();
    if FOLDER_LISTS.contains(&name) {
        let all: Vec<PathBuf> = std::env::split_paths(value).collect();
        let kept: Vec<&PathBuf> =
            all.iter().filter(|e| unsafe_folder(e, seen, writable).is_none()).collect();
        if kept.len() == all.len() {
            return Ok(None);
        }
        let joined = std::env::join_paths(kept).map_err(|e| format!("{shown}: {e}"))?;
        return Ok(Some(joined));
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
    if name == NODE_OPTIONS {
        for module in node_modules(value) {
            // A bare name (`ts-node/register`) is looked up from the folder Node runs in, the
            // session's own, as a relative one is.
            let why = if module.as_bytes().first() == Some(&b'/') {
                unsafe_folder(Path::new(module), seen, writable)
            } else {
                Some("not an absolute path, so looked up in the folder the command runs in")
            };
            if let Some(why) = why {
                return Err(refusal(&shown, module, why));
            }
        }
        return Ok(None);
    }
    Ok(None)
}

/// Why a start is refused over `entry` of variable `name`.
fn refusal(name: &str, entry: &OsStr, why: &str) -> String {
    let entry = crate::untrusted::line(&entry.to_string_lossy()).to_string();
    format!(
        "{name} names {entry}, which is {why}: a sandboxed session's programs would load it \
         outside the sandbox; take it out of {name} to start sandboxed"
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

/// The modules a `NODE_OPTIONS` value loads (`--require`, `-r`, `--import`, `--loader`,
/// `--experimental-loader`, as `--flag=value` or `--flag value`), each as written. Split on
/// spaces, as Node splits it; quotes are taken off a value Node would take them off.
fn node_modules(value: &OsStr) -> impl Iterator<Item = &OsStr> {
    const LOADS: [&str; 5] = ["--require", "-r", "--import", "--loader", "--experimental-loader"];
    let words: Vec<&[u8]> =
        value.as_bytes().split(|b| b.is_ascii_whitespace()).filter(|w| !w.is_empty()).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        if LOADS.iter().any(|f| word == f.as_bytes()) {
            if let Some(next) = words.get(i + 1) {
                out.push(unquoted(next));
            }
            i += 2;
            continue;
        }
        let split = word.iter().position(|b| *b == b'=');
        if let Some(at) = split
            && LOADS.iter().any(|f| &word[..at] == f.as_bytes())
        {
            out.push(unquoted(&word[at + 1..]));
        }
        i += 1;
    }
    out.into_iter().map(OsStr::from_bytes)
}

/// `w` without the quotes around it, if it has a pair.
fn unquoted(w: &[u8]) -> &[u8] {
    match (w.first(), w.last()) {
        (Some(b'"'), Some(b'"')) | (Some(b'\''), Some(b'\'')) if w.len() >= 2 => &w[1..w.len() - 1],
        _ => w,
    }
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

/// Variables that set git's configuration over every file, which a session's environment would
/// put over the pins: `GIT_CONFIG_PARAMETERS` (what `git -c` passes on) is read after
/// `GIT_CONFIG_COUNT`'s pairs, so it's taken out (`git_pins`); a settings file's `env` block, which
/// the CLI applies after taskman's environment, refuses the start when it sets any of them
/// (`overrides_pins`).
const GIT_CONFIG_VARS: [&str; 2] = ["GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS"];

/// Whether variable `name` would put git's configuration over the pins (`GIT_CONFIG_VARS`, and a
/// `GIT_CONFIG_KEY_n` or `GIT_CONFIG_VALUE_n`).
pub fn overrides_pins(name: &str) -> bool {
    GIT_CONFIG_VARS.contains(&name)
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
        Some(v) => v.to_str().and_then(|v| v.trim().parse::<usize>().ok()).ok_or_else(|| {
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
        Ok(got.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn folder_lists_keep_only_absolute_folders_there_and_outside_the_write_list() {
        for name in FOLDER_LISTS {
            assert_eq!(judged(name, "/usr/bin:/usr/lib"), Ok(None), "{name}");
            let mixed = "/usr/bin::./bin:bin:/clone/bin:/home/u/bin:/gone:/tmp/s/x:/usr/lib";
            assert_eq!(judged(name, mixed), Ok(Some("/usr/bin:/usr/lib".into())), "{name}");
            assert_eq!(judged(name, ""), Ok(Some(String::new())), "{name}");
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
    fn node_options_refuse_a_module_that_isnt_absolute_and_outside() {
        assert_eq!(judged(NODE_OPTIONS, "--max-old-space-size=4096"), Ok(None));
        assert_eq!(judged(NODE_OPTIONS, "--require /opt/lib/x.so"), Ok(None));
        for bad in [
            "--require ./hook.js",
            "-r hook.js",
            "--require=ts-node/register",
            "--import \"./x.mjs\"",
            "--loader=/clone/lib.so",
            "--experimental-loader /gone",
        ] {
            assert!(judged(NODE_OPTIONS, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_the_paths_the_rules_look_at() {
        let env: Vec<(OsString, OsString)> = [
            ("PATH", "/usr/bin:bin:/clone/bin"),
            ("LD_PRELOAD", "/opt/lib/x.so libc.so"),
            ("NODE_OPTIONS", "-r /opt/a.js --require b.js"),
            ("HOME", "/home/u"),
        ]
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let named: Vec<String> = named(&env).iter().map(|p| p.display().to_string()).collect();
        assert_eq!(named, ["/usr/bin", "/clone/bin", "/opt/lib/x.so", "/opt/a.js"]);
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
        for name in ["GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_3", "GIT_CONFIG_PARAMETERS"] {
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
            let kept = match judge(OsStr::new("PATH"), OsStr::new(&value), &seen, &Writable(&w)) {
                Ok(None) => value.clone(),
                Ok(Some(v)) => v.to_string_lossy().into_owned(),
                Err(e) => return Err(TestCaseError::fail(e)),
            };
            for e in std::env::split_paths(&kept).filter(|_| !kept.is_empty()) {
                prop_assert!(e == Path::new("/usr/bin") || e == Path::new("/usr/lib"), "{kept}");
            }
        }
    }
}
