//! Whether a sandboxed project's repository is one its sessions' clones can be made of and brought
//! back into (the layouts taken, and a refusal with what to do for the rest), looked at by the
//! preflight before each start. A plain checkout and a linked worktree are; a `.git` that names a
//! separate git folder, a submodule, a SHA-256, partial or shallow repository aren't, nor a
//! repository or state folder on a drive where a file can't be moved in without perhaps replacing
//! one there. The clone code refuses most of these again as it works (`clone::make`,
//! `clone::fetch`): this says so at the start, with what to do.

use crate::git::Folders;
use crate::jail::Host;
use crate::untrusted;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long reading the repository's configuration may take.
const GIT_LIMIT: Duration = Duration::from_secs(30);

/// What a repository taskman can't clone for a sandboxed session says to do.
const FULL_SHA1: &str = "run the session normally; sandboxed sessions need a full SHA-1 repository";

/// What a project's `.git` is.
#[derive(Debug, PartialEq)]
pub enum Kind {
    /// A folder: the repository's own git folder.
    Checkout,
    /// A file or link that leads to a linked worktree's record, whose common folder is another.
    Worktree,
    /// A file or link that leads to a bare repository, kept beside the worktrees made from it (a
    /// `.bare` folder, say).
    Bare,
    /// A file or link that leads to a whole git folder of its own, elsewhere.
    Separate(PathBuf),
    /// A file or link that leads to a git folder kept in another repository's `modules`.
    Submodule,
}

/// What `repo`'s `.git` is, given its git folders as `git::project_folders` found them, and
/// whether the git folder is a bare repository's (`core.bare`).
pub fn kind(repo: &Path, folders: &Folders, bare: bool) -> Kind {
    if std::fs::symlink_metadata(repo.join(".git")).is_ok_and(|m| m.is_dir()) {
        return Kind::Checkout;
    }
    if folders.git_dir != folders.common {
        return Kind::Worktree;
    }
    if bare {
        return Kind::Bare;
    }
    // A submodule's git folder is in its outer repository's: `<outer>/.git/modules/<name>`,
    // `modules` nested again for a submodule's own.
    let kept = folders.git_dir.ancestors().any(|a| {
        a.file_name().is_some_and(|n| n == "modules")
            && a.parent().is_some_and(|p| p.join("HEAD").is_file() && p.join("objects").is_dir())
    });
    if kept { Kind::Submodule } else { Kind::Separate(folders.git_dir.clone()) }
}

/// Why `repo`'s `.git` refuses a sandboxed start, with what to do, if it does.
pub fn kind_refusal(repo: &Path, kind: &Kind) -> Option<String> {
    let shown = untrusted::path(repo);
    match kind {
        Kind::Checkout | Kind::Worktree | Kind::Bare => None,
        Kind::Separate(git_dir) => Some(format!(
            "{shown}'s .git names a separate git folder, {}, which sandboxed sessions' clones \
             can't be kept beside: add the checkout that holds the git folder as the project, or \
             run the session normally",
            untrusted::path(git_dir)
        )),
        Kind::Submodule => Some(format!(
            "{shown} is a submodule of another repository: add the outer repository as the \
             project, or run the session normally"
        )),
    }
}

/// The entries of `git config -z --get-regexp`'s output: each name, and its value (None for a
/// name with no `=`, which git takes for true).
fn entries(out: &[u8]) -> Vec<(String, Option<String>)> {
    out.split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .map(|e| {
            let e = String::from_utf8_lossy(e);
            match e.split_once('\n') {
                Some((k, v)) => (k.to_string(), Some(v.to_string())),
                None => (e.to_string(), None),
            }
        })
        .collect()
}

/// Why the repository at `repo` refuses a sandboxed start by its configuration, if it does: what
/// git said of its `extensions` (`ext`) and its remotes' `promisor` (`promisors`, as booleans).
/// Its object format must be SHA-1, and it mustn't be a partial clone, by the extension or by a
/// promisor remote: a clone of it would lack objects, which a fetch would then ask a remote for.
pub fn config_refusal(
    repo: &Path,
    ext: &[(String, Option<String>)],
    promisors: &[(String, Option<String>)],
) -> Option<String> {
    let shown = untrusted::path(repo);
    for (k, v) in ext {
        let v = v.as_deref().unwrap_or("");
        if k == "extensions.objectformat" && !v.eq_ignore_ascii_case("sha1") {
            let format = untrusted::line(v);
            return Some(format!(
                "{shown} keeps its objects as {format} (extensions.objectFormat), not SHA-1: \
                 {FULL_SHA1}"
            ));
        }
        if k == "extensions.partialclone" {
            return Some(format!(
                "{shown} is a partial clone (extensions.partialClone), missing objects a clone \
                 of it needs: {FULL_SHA1}"
            ));
        }
    }
    let promisor = promisors.iter().find(|(_, v)| v.as_deref().is_none_or(|v| v == "true"))?;
    let remote = promisor.0.strip_prefix("remote.").and_then(|r| r.strip_suffix(".promisor"));
    Some(format!(
        "{shown} is a partial clone (its remote {} is a promisor), missing objects a clone of it \
         needs: {FULL_SHA1}",
        untrusted::line(remote.unwrap_or(&promisor.0))
    ))
}

/// What git says of the repository's own configuration file, `common/config`, for `pattern`:
/// read as a file alone, with none it includes and none of the user's, as git reads a
/// repository's extensions. `bool` has git read each value as a boolean.
fn read_config(
    host: &Host,
    repo: &Path,
    common: &Path,
    pattern: &str,
    bool: bool,
) -> Result<Vec<(String, Option<String>)>, String> {
    let file = common.join("config");
    let mut cmd = host.own_git();
    cmd.args(["config", "--no-includes", "-z", "--file"]).arg(&file);
    if bool {
        cmd.arg("--type=bool");
    }
    cmd.args(["--get-regexp", pattern]);
    let couldnt = |why: String| {
        format!(
            "taskman couldn't read {}'s settings in {} ({why}): fix that file, or run \
             the session normally",
            untrusted::path(repo),
            untrusted::path(&file)
        )
    };
    let out = crate::proc::run(&mut cmd, GIT_LIMIT).map_err(|e| couldnt(e.to_string()))?;
    match out.status.code() {
        Some(0) => Ok(entries(&out.stdout)),
        // Nothing matches.
        Some(1) => Ok(Vec::new()),
        _ => {
            let said = String::from_utf8_lossy(&out.stderr);
            Err(couldnt(untrusted::line(said.trim()).to_string()))
        }
    }
}

/// Moves a file into `dir` as a fetch moves an object in (`clone::fetch::put`), in a folder
/// named `name` made for it and removed after: Err when the drive takes neither a hard link nor
/// a rename that refuses to replace a file, where a move could replace one that's there.
pub fn moves(dir: &Path, name: &str) -> Result<(), String> {
    let probe = dir.join(name);
    std::fs::create_dir(&probe).map_err(|e| e.to_string())?;
    let (from, to) = (probe.join("from"), probe.join("to"));
    let moved = std::fs::write(&from, "probe")
        .map_err(|e| e.to_string())
        .and_then(|()| crate::clone::fetch::put(&from, &to).map_err(|e| e.to_string()))
        .and_then(|()| {
            let there = std::fs::read_to_string(&to).is_ok_and(|t| t == "probe");
            if there { Ok(()) } else { Err("the file moved isn't there".into()) }
        });
    let _ = std::fs::remove_dir_all(&probe);
    moved
}

/// Whether git's answer for `core.bare` (as a boolean) says the repository is bare.
fn bare(bools: &[(String, Option<String>)]) -> bool {
    bools.iter().any(|(k, v)| k == "core.bare" && v.as_deref() == Some("true"))
}

/// Err with why, when the project at `repo`, whose git folders are `folders`, is one a clone isn't
/// made of: its `.git` names a separate git folder, or it's a submodule. The clone code's own
/// check, as it makes the clone (`clone::make::repository`); the preflight said so already.
pub fn not_apart(host: &Host, repo: &Path, folders: &Folders) -> Result<(), String> {
    let bools = read_config(host, repo, &folders.common, r"^core\.bare$", true)?;
    kind_refusal(repo, &kind(repo, folders, bare(&bools))).map_or(Ok(()), Err)
}

/// Why project `repo` refuses a sandboxed start of the clone with id `id`, if it does: what its
/// `.git` is, whether it's shallow, its object format and partial clone, and whether its objects'
/// folder and taskman's state folder take a move that can't replace a file. git runs as `host`
/// runs it, on the configuration file alone.
pub fn refusal(host: &Host, repo: &Path, id: &str) -> Option<String> {
    let shown = untrusted::path(repo);
    let folders = match crate::git::project_folders(repo) {
        Ok(f) => f,
        Err(e) => return Some(e.to_string()),
    };
    let ext = read_config(
        host,
        repo,
        &folders.common,
        r"^extensions\.(objectformat|partialclone)$",
        false,
    );
    let bools =
        read_config(host, repo, &folders.common, r"^(core\.bare|remote\..*\.promisor)$", true);
    let (ext, bools) = match (ext, bools) {
        (Ok(ext), Ok(bools)) => (ext, bools),
        (Err(why), _) | (_, Err(why)) => return Some(why),
    };
    if let Some(why) = kind_refusal(repo, &kind(repo, &folders, bare(&bools))) {
        return Some(why);
    }
    if folders.common.join("shallow").exists() {
        return Some(format!(
            "{shown} is shallow (.git/shallow), missing commits a clone of it needs: fetch its \
             whole history with git fetch --unshallow, or {FULL_SHA1}"
        ));
    }
    let promisors: Vec<_> = bools.into_iter().filter(|(k, _)| k.starts_with("remote.")).collect();
    if let Some(why) = config_refusal(repo, &ext, &promisors) {
        return Some(why);
    }
    let random = match crate::util::random_hex() {
        Ok(r) => r,
        Err(e) => return Some(format!("taskman couldn't name a folder to try its drive: {e}")),
    };
    // As the clone's own quarantine is named, so a probe a crash left is cleared with them.
    let objects = folders.common.join("objects");
    if let Err(e) = moves(&objects, &format!("{}{id}-{random}", crate::clone::fetch::INCOMING)) {
        return Some(format!(
            "{shown}'s objects, in {}, are on a drive where taskman can't move a file in without \
             perhaps replacing one ({e}): move the project to a local Linux filesystem, or run \
             the session normally",
            untrusted::path(&objects)
        ));
    }
    if let Err(e) = moves(&host.state, &format!("moves-probe-{random}")) {
        return Some(format!(
            "taskman's state folder, {}, is on a drive where it can't move a file in without \
             perhaps replacing one ({e}): move taskman's state folder to a local Linux \
             filesystem (XDG_STATE_HOME)",
            untrusted::path(&host.state)
        ));
    }
    None
}

#[cfg(test)]
mod tests;
