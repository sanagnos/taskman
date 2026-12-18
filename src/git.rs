//! Running git: every call goes through `proc::run`, so a git stuck on a lock or an unreachable
//! remote gives up at its caller's limit. Each call names its git folder outright (`pinned`): a
//! project's own is found as git finds it, and a ticket's worktree only in the repository's own
//! records, so a pointer file a session can write never decides which configuration git reads.
//! Where the folder can't be named, git isn't run at all (`refused`).

use crate::{proc, untrusted};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// The variables that say where a repository is, which a git taskman runs never inherits: its
/// folder is named by `pinned`.
const LOCATION_VARS: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
];

/// Settings every git taskman runs is given on its command line, which outranks every
/// configuration file: so its own calls, most of which only read, run no helper program a
/// configuration names for them, a file monitor on `status` and `ls-files` or a signature checker
/// on `log`. A `config.worktree` in a git folder is such a file once `extensions.worktreeConfig`
/// is on, and nothing switches that off for one call. Hooks, the remote's transport and filters
/// stay as configured: they're the repository's own way of working, which taskman's fetch and
/// checkouts follow (see "taskman's own git calls" in docs/design.md). Before git 2.36,
/// `core.fsmonitor=false` is read as a hook's path, which fails to run, and git then looks at
/// every file itself: the same answer, as slowly as with no monitor.
const OVERRIDES: [&str; 2] = ["core.fsmonitor=false", "log.showSignature=false"];

/// No automatic gc or maintenance, for git on a repository taskman makes or fetches into for
/// itself, and a test's: a fetch or a commit starts `git maintenance run --auto`, which since git
/// 2.47 carries on in the background once the command has ended, holding a lock in
/// `.git/objects` and perhaps writing packs, so a folder deleted soon after (a clone whose making
/// failed past its fetch, a test's scratch folder) would be written into as it's removed, and its
/// deletion fail. git that taskman runs in a user's repository for them keeps the user's.
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(dead_code, reason = "only clones use it, on Linux; tests use it everywhere")
)]
pub(crate) const NO_UPKEEP: [&str; 4] = ["-c", "gc.auto=0", "-c", "maintenance.auto=false"];

/// How long git gets to say whether it trusts a repository (`trusted`), where the caller has no
/// limit of its own.
const ASK_LIMIT: Duration = Duration::from_secs(10);

/// `git -C dir`, for a call that needs more than [`run`] gives it (an environment, stdin, a lock
/// shared with it). `dir` is a project's own folder, whose git folders are found as git finds
/// them (`own_folders`); a ticket's worktree is [`command_in`]'s. Err when git isn't run there
/// (`refused`).
pub fn command(dir: &Path) -> io::Result<Command> {
    command_in(dir, dir)
}

/// `git -C dir` for `dir`, the checkout of the project at `repo` or one of the worktrees its
/// records name, with the git folder named outright (`pinned`) and `OVERRIDES` before the
/// caller's arguments. Err when git isn't run there (`refused`).
pub fn command_in(repo: &Path, dir: &Path) -> io::Result<Command> {
    command_within(repo, dir, ASK_LIMIT)
}

/// [`command_in`], with `limit` for whatever git has to be asked first (`trusted`).
///
/// Only `GIT_DIR` is named as a rule, which is what keeps git from going by a `.git` file in
/// `dir`; the checkout is the folder git runs in. The common folder is named too
/// (`GIT_COMMON_DIR`) only where git wouldn't find it for itself (`Pin::common`). Everything
/// named here reaches what git starts in turn, the repository's hooks among them, and a hook
/// that works in another repository (a `post-checkout` installing a tool from one) fails with a
/// common folder named for it, though it clears the variables git itself sets.
fn command_within(repo: &Path, dir: &Path, limit: Duration) -> io::Result<Command> {
    allowed(repo, dir)?;
    let pin = pinned(repo, dir, limit)?;
    let mut cmd = plain();
    cmd.arg("-C").arg(dir);
    for setting in OVERRIDES {
        cmd.args(["-c", setting]);
    }
    cmd.env("GIT_DIR", &pin.git_dir);
    if let Some(common) = &pin.common {
        cmd.env("GIT_COMMON_DIR", common);
    }
    Ok(cmd)
}

/// `git` with nothing inherited that says where a repository is.
fn plain() -> Command {
    let mut cmd = Command::new("git");
    // Without the locks git takes only to save work for later, as `git status` writing back the
    // index it refreshed: one stopped at quit, or at its limit, can't leave a `.lock` behind that
    // fails the next commit there, and one still running can't fail the session's commit meanwhile.
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd
}

/// Whether git may run in `dir` of the project at `repo` at all: the one place for a rule about
/// where taskman never runs git. Never with a sandboxed session's own clone as either
/// (`clone::allowed`).
fn allowed(repo: &Path, dir: &Path) -> io::Result<()> {
    crate::clone::allowed(repo, dir)
}

/// `git -C dir args`, given up after `limit`.
pub fn run(dir: &Path, args: &[&str], limit: Duration) -> io::Result<Output> {
    run_in(dir, dir, args, limit)
}

/// [`run`] in `dir`, `repo`'s checkout or one of its worktrees. `limit` is for all of it, what
/// git is asked first included (`trusted`): a caller with a time of its own to keep, as a hook
/// has, gave it for the call as a whole.
pub fn run_in(repo: &Path, dir: &Path, args: &[&str], limit: Duration) -> io::Result<Output> {
    let started = Instant::now();
    let mut cmd = command_within(repo, dir, limit)?;
    let left = limit.saturating_sub(started.elapsed());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    proc::run(cmd.args(args), left)
}

/// Whether `e` is git not having been run at all (`command_in`'s refusal), rather than a git
/// that couldn't start or took too long.
pub fn refused(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
}

/// Why a git call gave no output, as a reply shows it: a refusal is a sentence of its own.
pub fn why(e: &io::Error) -> String {
    if refused(e) { e.to_string() } else { format!("could not run git: {e}") }
}

/// The error for git not being run in `dir`, saying `why`.
fn refusal(dir: &Path, why: &str) -> io::Error {
    let text = format!("git isn't run in {}: {why}", untrusted::path(dir));
    io::Error::new(io::ErrorKind::PermissionDenied, text)
}

/// A checkout's git folders, as taskman found them.
#[derive(Debug, Clone, PartialEq)]
struct Found {
    git_dir: PathBuf,
    common: PathBuf,
    /// The checkout itself; None in a repository with none of its own (a bare one).
    checkout: Option<PathBuf>,
}

/// What one git call is given.
#[derive(Debug, Clone, PartialEq)]
struct Pin {
    git_dir: PathBuf,
    /// The repository's common folder, when git given `git_dir` wouldn't find it for itself
    /// (`finds_common`): a `commondir` added to a `.git` folder, or a worktree record's naming
    /// another folder. None otherwise, which is nearly always. Named, it decides whose
    /// configuration, hooks and objects git uses. Not whose branches: git's ref store goes by the
    /// `commondir` file whatever the variable says (git 2.43), so with such a file an answer about
    /// a branch can be the other folder's, though nothing of that folder's runs.
    common: Option<PathBuf>,
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// The git folders of the checkout at `repo` itself, a project's own, found as git finds them.
/// `.git` when that's a folder; a `commondir` in it is never followed, since a real one has none,
/// and a session that can write the git folder could add one naming a folder whose configuration
/// git would read and run commands from (`uploadpack`, `core.sshCommand`). When `.git` is a file
/// (a checkout made with `--separate-git-dir`, a submodule's, a linked worktree used as a
/// project), the folder it names and that folder's `commondir`: the pointer is the user's own,
/// and there is no other record of where such a repository is. A folder that is itself a git
/// folder (a bare repository, which worktrees are still made from) has no checkout.
fn own_folders(repo: &Path) -> io::Result<Found> {
    let repo = absolute(repo);
    if !repo.is_dir() {
        return Err(refusal(&repo, "the folder is gone"));
    }
    let dot = repo.join(".git");
    if dot.is_dir() {
        return Ok(Found { git_dir: dot.clone(), common: dot, checkout: Some(repo) });
    }
    if let Some(named) = named_in(&dot, "gitdir: ") {
        // Beside the file when relative, as git takes it, and kept as written (a submodule's
        // `../.git/modules/x`, a path through a link): git matches `includeIf "gitdir:"` against
        // it as well as where it leads, as it does for the user. The guard compares it both as
        // written and where it leads, and one written through `..` by the part before its first
        // `..` and where the whole leads (`apart_resolved`).
        let git_dir = repo.join(named);
        if !git_dir.is_dir() {
            return Err(refusal(&repo, "its .git file names a folder that isn't there; check it"));
        }
        let common = recorded_in(&git_dir).unwrap_or_else(|| git_dir.clone());
        return Ok(Found { git_dir, common, checkout: Some(repo) });
    }
    if dot.symlink_metadata().is_ok() {
        return Err(refusal(
            &repo,
            "its .git file names no folder git and taskman read alike; check it",
        ));
    }
    if is_git_dir(&repo) {
        return Ok(Found { git_dir: repo.clone(), common: repo, checkout: None });
    }
    Err(refusal(&repo, "it isn't a git repository"))
}

/// The git folders of the project at `repo`, as `own_folders` finds them: its git folder and its
/// common folder, which a `.git` file can put anywhere. Found each time it's asked, as a `.git`
/// file can change; Err when they can't be (the folder gone, a `.git` that names nothing).
/// Looks at the disk, so not for the UI thread.
pub fn project_git_folders(repo: &Path) -> io::Result<Vec<PathBuf>> {
    own_folders(repo).map(|f| vec![f.git_dir, f.common])
}

/// Whether `repo` is a folder seen to hold no repository: no `.git` in it, and seen to lack what
/// git needs to take it for a git folder itself (a bare repository, or a worktree's record): its
/// `HEAD`, or its `refs` and a `commondir`. git looks for `HEAD` in the folder, and for `objects`
/// and `refs` in its common folder, which a `commondir` file can put elsewhere; so `objects`
/// alone decides nothing. This goes by the folder's own files, not by the environment of a git
/// run later, which no look at a folder can see (`GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`). So an
/// agent's notes with a `refs/` folder in them are plain, as are ones with `HEAD` and `objects`.
/// A folder whose entries can't be looked at isn't known to be plain. Looks at the disk, so not
/// for the UI thread.
pub fn plain_folder(repo: &Path) -> bool {
    let absent = |name: &str| {
        let seen = repo.join(name).symlink_metadata();
        matches!(seen, Err(e) if e.kind() == io::ErrorKind::NotFound)
    };
    repo.is_dir() && absent(".git") && (absent("HEAD") || (absent("refs") && absent("commondir")))
}

/// The common folder of the repository at `repo` (`own_folders`): where its branches are, and
/// the state of each of its checkouts. Looks at the disk, so not for the UI thread.
#[cfg(target_os = "linux")]
pub fn common_folder(repo: &Path) -> io::Result<PathBuf> {
    own_folders(repo).map(|f| f.common)
}

/// The repository whose worktree records hold `git_dir`, when it's one: git keeps each linked
/// worktree's record at `<common>/worktrees/<name>`, so that's where its common folder is. Not the
/// record's own `commondir` file, which sits beside every other record, where any of the
/// repository's sessions can write it.
fn recorded_in(git_dir: &Path) -> Option<PathBuf> {
    let records = git_dir.parent()?;
    let common = records.parent()?;
    let held = records.file_name() == Some(std::ffi::OsStr::new("worktrees")) && is_git_dir(common);
    held.then(|| common.to_path_buf())
}

/// Whether git, given `git_dir`, takes `common` for the repository's common folder by itself: by
/// the `commondir` file there, or with none the git folder itself.
fn finds_common(git_dir: &Path, common: &Path) -> bool {
    let pointer = git_dir.join("commondir");
    let found = match named_in(&pointer, "") {
        Some(named) => git_dir.join(named),
        // Something is there that names no folder: whatever git makes of it isn't `common`.
        None if pointer.symlink_metadata().is_ok() => return false,
        None => git_dir.to_path_buf(),
    };
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    real(&found).is_some_and(|found| Some(found) == real(common))
}

/// Whether `dir` is a git folder itself, by what git looks for in one.
fn is_git_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// How much of one of git's small files is read (`small_file`): a pointer longer than this
/// names nothing. git's own limit for a `.git` file, which it refuses past 1 MiB.
const SMALL_FILE: u64 = 1 << 20;

/// `file`, one of the small files git keeps beside a repository, whole. None for anything but a
/// regular file, opened without waiting, so a named pipe put in its place holds nothing up, and
/// for one longer than `SMALL_FILE`.
fn small_file(file: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f =
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(file).ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(SMALL_FILE + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= SMALL_FILE).then_some(bytes)
}

/// The path a small file names after `prefix`: a `.git` file's `gitdir: `, a worktree record's
/// `gitdir` or `commondir`, a git folder's `HEAD` (`ref: refs/heads/`). None when it isn't a
/// regular file (`small_file`) or names none (`pointer`).
fn named_in(file: &Path, prefix: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let bytes = small_file(file)?;
    let path = pointer(&bytes, prefix)?;
    Some(PathBuf::from(std::ffi::OsString::from_vec(path.to_vec())))
}

/// What a small file git reads with its end trimmed names after `prefix`: a worktree record's
/// `gitdir`, a git folder's `HEAD`. git takes every space, tab and line end off their end
/// (`strbuf_rtrim`), unlike a `.git` file or `commondir` (`named_in`); what's left must still be
/// one path, as `pointer` takes it.
fn trimmed_in(file: &Path, prefix: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let bytes = small_file(file)?;
    let path = pointer(bytes.trim_ascii_end(), prefix)?;
    Some(PathBuf::from(std::ffi::OsString::from_vec(path.to_vec())))
}

/// The path `bytes`, a pointer file's whole content, names after `prefix`, read as git reads a
/// `.git` file or a `commondir` (`read_gitfile_gently`, `get_common_dir_noenv`): the whole file,
/// with every `\n` and `\r` taken off its end, and nothing else, so a space or tab at the end of
/// the path is part of it, as it is to git. What git would read otherwise is refused (None): a
/// line end, or a NUL, inside the path, or no path at all.
fn pointer<'a>(bytes: &'a [u8], prefix: &str) -> Option<&'a [u8]> {
    let mut body = bytes;
    while let [rest @ .., b'\n' | b'\r'] = body {
        body = rest;
    }
    let path = body.strip_prefix(prefix.as_bytes())?;
    let odd = path.iter().any(|b| matches!(b, b'\n' | b'\r' | 0));
    (!odd && !path.is_empty()).then_some(path)
}

/// The linked worktrees the git folder `common` records: for each, the folder its record names,
/// resolved, and the record, which is that worktree's git folder. In the records' own order by
/// name, so two that claim one folder always give the same one.
fn records(common: &Path) -> Vec<(PathBuf, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(common.join("worktrees")) else { return Vec::new() };
    let mut records: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    records.sort();
    let named = |record: PathBuf| {
        let git_file = record.join(trimmed_in(&record.join("gitdir"), "")?);
        Some((std::fs::canonicalize(git_file.parent()?).ok()?, record))
    };
    records.into_iter().filter_map(named).collect()
}

/// The repository's main checkout and its git folder, as found from `own`, the project's: the
/// project's own folder when it is the main checkout; when the project is itself a linked
/// worktree, the folder holding the common folder, when that folder's `.git` is the common folder
/// (a `.git` folder, or a `.git` link to a folder beside it inside the checkout, such as
/// `.git -> .git-real`). None for a bare repository, and for a linked worktree of one whose main
/// checkout keeps its git folder elsewhere, which nothing taskman reads records: made with
/// `--separate-git-dir`, a submodule's, under the outer repository's `.git/modules`, or a `.git`
/// link to a folder outside the checkout (`.git -> ../acme.git`; docs/roadmap.md).
fn main_checkout(own: &Found) -> Option<(PathBuf, PathBuf)> {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let common = real(&own.common)?;
    if real(&own.git_dir)? == common {
        return Some((real(own.checkout.as_deref()?)?, own.git_dir.clone()));
    }
    let parent = common.parent()?;
    let theirs = real(&parent.join(".git")).as_ref() == Some(&common);
    theirs.then(|| (parent.to_path_buf(), own.common.clone()))
}

/// Every checkout of the repository `own` is the project's, each resolved, with its git folder:
/// the main checkout first (`main_checkout`), then the linked worktrees its records name.
fn checkouts(own: &Found) -> Vec<(PathBuf, PathBuf)> {
    main_checkout(own).into_iter().chain(records(&own.common)).collect()
}

/// What git is given for `dir`: the project's own git folder (`own_folders`) when `dir` is the
/// project's folder `repo`; for the repository's main checkout when the project is a linked
/// worktree, its `.git`; for a linked worktree, its record in the repository's `worktrees/`,
/// found by the record's `gitdir` naming the worktree. Never from the worktree's own `.git` file,
/// which is in its session's reach: a worktree no record names gets no git at all, rather than
/// whichever repository that file points at. `limit` is for asking git, where it has to be
/// (`trusted`).
fn pinned(repo: &Path, dir: &Path, limit: Duration) -> io::Result<Pin> {
    let own = own_folders(repo)?;
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let Some(here) = real(dir) else { return Err(refusal(dir, "the folder is gone")) };
    // The guard's second look, at where the paths lead: a link, or a `.git` link or file, can
    // lead into a clone from a path that isn't in one. Before anything in the git folder is read
    // further, or git asked.
    apart_resolved(&[dir, repo, &own.git_dir, &own.common])?;
    let found = if real(repo).as_ref() == Some(&here) {
        own
    } else {
        let recorded = checkouts(&own).into_iter().find(|(root, _)| *root == here);
        let Some((_, record)) = recorded else {
            let why = format!(
                "{} has no worktree record that names it. If the folder was moved, run git worktree repair in it; otherwise close the ticket and add it again",
                untrusted::path(repo)
            );
            return Err(refusal(dir, &why));
        };
        // The record git is given as its folder, which a link could put in a clone too.
        apart_resolved(&[&record])?;
        Found { git_dir: record, common: own.common, checkout: Some(absolute(dir)) }
    };
    trusted(&found, limit)?;
    let common = (!finds_common(&found.git_dir, &found.common)).then_some(found.common);
    Ok(Pin { git_dir: found.git_dir, common })
}

/// The guard (`clone::allowed_resolved`) on `folders`, each as given and as resolved: one that
/// can't be resolved is one git can't open either, but is compared as given all the same. One
/// written through `..` (a submodule's git folder), which the guard takes no `..` of as written,
/// is compared where it leads, by the part before each `..`, resolved and as written, and whole as
/// written: git walks each such part and the rest after the last, so a folder there in a clone,
/// which its session could make a link between this check and git's, is refused. So is each folder
/// the walk passes through following links (`walked`), as a link of the user's can lead through a
/// clone and out of it with `..`. One that leads nowhere is still given, and refused.
fn apart_resolved(folders: &[&Path]) -> io::Result<()> {
    use std::path::Component;
    let real: Vec<PathBuf> = folders.iter().filter_map(|p| std::fs::canonicalize(p).ok()).collect();
    let through = |p: &&Path| p.components().any(|c| c == Component::ParentDir);
    let resolves = |p: &&Path| std::fs::canonicalize(p).is_ok();
    // The part before each `..`: where git's walk has got to when it meets it, resolved, and
    // as written with the `..`s before it taken off a folder each; and the whole as written so,
    // which is where the walk goes after the last.
    let mut before: Vec<PathBuf> = Vec::new();
    for p in folders.iter().filter(|p| through(p)) {
        let mut written = PathBuf::new();
        let mut walked = PathBuf::new();
        for c in p.components() {
            match c {
                Component::ParentDir => {
                    before.extend(std::fs::canonicalize(&walked));
                    before.push(written.clone());
                    written.pop();
                }
                Component::CurDir => {}
                c => written.push(c),
            }
            walked.push(c);
        }
        before.push(written);
    }
    before.extend(folders.iter().flat_map(|p| walked(p)));
    let all: Vec<&Path> = (folders.iter().copied())
        .filter(|p| !(through(p) && resolves(p)))
        .chain(real.iter().map(PathBuf::as_path))
        .chain(before.iter().map(PathBuf::as_path))
        .collect();
    crate::clone::allowed_resolved(&all)
}

/// Each folder the kernel passes through on the way to `p`, as it follows links (each a full path
/// with no link or `..` in it): up to the first part that isn't there, or 40 links, where the
/// kernel stops too. A link through a folder that isn't the user's, say a clone's, is one its
/// session can change between a look at the end and git's open.
fn walked(p: &Path) -> Vec<PathBuf> {
    use std::path::Component;
    let mut left: Vec<std::ffi::OsString> = Vec::new();
    let push = |left: &mut Vec<_>, p: &Path| {
        left.extend(p.components().rev().map(|c| c.as_os_str().to_os_string()));
    };
    push(&mut left, p);
    let (mut at, mut out, mut links) = (PathBuf::from("/"), Vec::new(), 0);
    while let Some(part) = left.pop() {
        match Path::new(&part).components().next() {
            Some(Component::RootDir) => at = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                at.pop();
            }
            Some(Component::Normal(name)) => {
                let next = at.join(name);
                let Ok(meta) = std::fs::symlink_metadata(&next) else { break };
                if meta.file_type().is_symlink() {
                    links += 1;
                    let Ok(to) = std::fs::read_link(&next) else { break };
                    if links > 40 {
                        break;
                    }
                    push(&mut left, &to);
                    continue;
                }
                at = next;
            }
            _ => continue,
        }
        out.push(at.clone());
    }
    out
}

/// The git folders host git is given for the project at `repo` where nothing else names them,
/// as for the git a clone is made with (`clone::make`): its git folder and common folder, found as
/// `own_folders` finds them, each resolved and kept apart from every clone, as given and resolved
/// (the guard, as `pinned` applies it), and the user's own, by git's rule for ownership
/// (`owners_looked_at`, as `pinned` asks it). The caller names both to git outright (`GIT_DIR`,
/// `GIT_COMMON_DIR`), so git discovers nothing: it follows no pointer file of its own, only those
/// taskman read as git reads them (`pointer`). Refused when the git folder names another common
/// folder (`commondir`), which git's ref store follows whatever it's told.
///
/// Only these folders are checked. What's inside them is the user's, and git follows it as it
/// is: an entry that is a link into a clone (`config`, `refs`, `packed-refs`, `objects`, which git
/// may write through), an `objects/info/alternates` line, or an `include.path` naming a clone's
/// file.
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(dead_code, reason = "only sandboxed sessions use it, on Linux; tested everywhere")
)]
pub fn project_folders(repo: &Path) -> io::Result<Folders> {
    allowed(repo, repo)?;
    let own = own_folders(repo)?;
    apart_resolved(&[repo, &own.git_dir, &own.common])?;
    let looked = owners_looked_at(&own);
    if looked.is_empty() || !looked.iter().all(|p| ours(p)) {
        return Err(refusal(
            repo,
            "it isn't yours; taskman makes clones of your own repositories only",
        ));
    }
    if !finds_common(&own.git_dir, &own.common) {
        let file = own.git_dir.join("commondir");
        let why = format!(
            "{} names another repository's git folder: a repository's own git folder has no \
             commondir (remove it), and a linked worktree's record holds ../..",
            untrusted::path(&file)
        );
        return Err(refusal(repo, &why));
    }
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    match (real(&own.git_dir), real(&own.common)) {
        (Some(git_dir), Some(common)) if git_dir.join("HEAD").is_file() && is_git_dir(&common) => {
            Ok(Folders { git_dir, common })
        }
        _ => Err(refusal(repo, "its .git doesn't lead to a git folder; check what it names")),
    }
}

/// A project's git folder and common folder, resolved (`project_folders`).
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(dead_code, reason = "only sandboxed sessions use it, on Linux; tested everywhere")
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub git_dir: PathBuf,
    pub common: PathBuf,
}

/// The paths whose owner is looked at before git is trusted with the repository `found`: at least
/// those git's setup.c gives `ensure_valid_ownership`, each with `lstat`: the folder it was found
/// from, resolved; the `.git` there, itself, not where a link leads; and the git folder,
/// resolved, which for a `.git` file is the folder it names. For a `.git` that is a link to a
/// folder, git looks at the link only, and this at where it leads too: stricter, so git may be
/// asked (`trusted`) where it wouldn't have needed asking, never trusted where it would refuse.
/// Empty when the folder isn't there.
fn owners_looked_at(found: &Found) -> Vec<PathBuf> {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let Some(at) = real(found.checkout.as_deref().unwrap_or(&found.git_dir)) else {
        return Vec::new();
    };
    let dot = at.join(".git");
    let dot = dot.symlink_metadata().is_ok().then_some(dot);
    let git_dir = real(&found.git_dir);
    std::iter::once(at).chain(dot).chain(git_dir).collect()
}

/// Whether `path` belongs to the user taskman runs as (`ours_as`).
fn ours(path: &Path) -> bool {
    #[cfg(test)]
    if tests::OTHER_OWNER.get().is_some() {
        return false;
    }
    // SAFETY: takes nothing and can't fail.
    let me = unsafe { libc::geteuid() };
    let sudo = std::env::var("SUDO_UID").ok().and_then(|uid| uid.parse::<u32>().ok());
    ours_as(path, me, sudo)
}

/// Whether `path` itself belongs to user `me` (`owned`), with `sudo` the user who ran sudo: a
/// link's own owner, as git's `lstat`; which paths to ask about is `owners_looked_at`'s. A path
/// that isn't there is no one's.
fn ours_as(path: &Path, me: u32, sudo: Option<u32>) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(owner) = std::fs::symlink_metadata(path).map(|m| m.uid()) else { return false };
    owned(owner, me, sudo)
}

/// git's rule for whether a repository owned by `owner` is the user's, who is `me`: theirs only,
/// except for root, to whom root's own count, and those of the user who ran sudo (`sudo`, from
/// `SUDO_UID`).
fn owned(owner: u32, me: u32, sudo: Option<u32>) -> bool {
    if me != 0 {
        return owner == me;
    }
    owner == 0 || sudo == Some(owner)
}

/// git asks who owns a repository before it trusts one it finds (`safe.directory`), and doesn't
/// ask when its folder is named for it, as it is here. So where the folders aren't the user's
/// own, git is asked first with nothing named, within `limit`: it must agree to run there, and
/// find the folders taskman found. `rev-parse` runs nothing a configuration names.
fn trusted(found: &Found, limit: Duration) -> io::Result<()> {
    let at = found.checkout.as_deref().unwrap_or(&found.git_dir);
    let looked = owners_looked_at(found);
    if !looked.is_empty() && looked.iter().all(|p| ours(p)) {
        return Ok(());
    }
    #[cfg(not(test))]
    let mut ask = plain();
    #[cfg(test)]
    let mut ask = tests::asker().unwrap_or_else(plain);
    // Without `--path-format=absolute`, which git before 2.31 doesn't know: the answers can be
    // relative to the folder asked, and are resolved here.
    ask.arg("-C").arg(at).args(["rev-parse", "--git-dir", "--git-common-dir"]);
    #[cfg(test)]
    if tests::OTHER_OWNER.get() == Some(true) {
        ask.env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1");
        ask.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    }
    let out = proc::run(&mut ask, limit)?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.lines().next().unwrap_or("it gave no reason");
        let said = untrusted::line(said.trim_start_matches("fatal: "));
        let why = format!("the folder isn't yours, and git won't run there ({said})");
        return Err(refusal(at, &why));
    }
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let answer = String::from_utf8_lossy(&out.stdout);
    let answer: Vec<Option<PathBuf>> = answer.lines().map(|l| real(&at.join(l))).collect();
    let named = [real(&found.git_dir), real(&found.common)];
    if answer == named && answer.iter().all(Option::is_some) {
        return Ok(());
    }
    let why =
        "the folder isn't yours, and its `.git` leads somewhere its repository's records don't";
    Err(refusal(at, why))
}

/// The checkout of the project at `repo` that holds `path`: the project's own folder, or the
/// deepest of the worktrees its records name. None when none does, or `repo` is no repository.
/// How a command learns which project the folder it's run from belongs to without asking git
/// there, where the answer would come from that folder's own `.git` file.
pub fn checkout_holding(repo: &Path, path: &Path) -> Option<PathBuf> {
    let own = own_folders(repo).ok()?;
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let here = real(path)?;
    let project = own.checkout.as_deref().and_then(real);
    let all = checkouts(&own).into_iter().map(|(root, _)| root);
    let holding = project.into_iter().chain(all).filter(|root| here.starts_with(root));
    holding.max_by_key(|root| root.components().count())
}

/// The checkouts of the project at `repo`, as `git worktree list` would give them but read from
/// the repository's own folders, running nothing: the main checkout first (the project's folder
/// when that can't be told, or a bare repository's own), then the linked worktrees its records
/// name, each with the branch its `HEAD` names and whether its record is locked. Each file is read
/// as `small_file` reads it, so a named pipe in place of a record's file holds nothing up, where
/// git's own `worktree list` waits on it. None when `repo` is no repository.
pub fn listed(repo: &Path) -> Option<crate::github::Worktrees> {
    let own = own_folders(repo).ok()?;
    let branch = |git_dir: &Path| {
        let named = trimmed_in(&git_dir.join("HEAD"), "ref: refs/heads/")?;
        named.to_str().map(str::to_string)
    };
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let mut out: crate::github::Worktrees = Vec::new();
    match (main_checkout(&own), &own.checkout) {
        (Some((path, git_dir)), _) => {
            out.push(crate::github::Worktree { branch: branch(&git_dir), path, locked: None });
        }
        // The main checkout couldn't be told: the project's own folder stands for it.
        (None, Some(at)) => {
            let path = real(at)?;
            out.push(crate::github::Worktree { branch: branch(&own.git_dir), path, locked: None });
        }
        // A bare repository, which git lists with no branch.
        (None, None) => {
            let path = real(&own.git_dir)?;
            out.push(crate::github::Worktree { branch: None, path, locked: None });
        }
    }
    for (path, record) in records(&own.common) {
        let locked = small_file(&record.join("locked"))
            .map(|why| String::from_utf8_lossy(&why).trim_end().to_string());
        out.push(crate::github::Worktree { branch: branch(&record), path, locked });
    }
    Some(out)
}

/// The folder git would take `path` to be in a repository at: the nearest one at or above it that
/// has a `.git`, or is itself a git folder. Read from the folders, running nothing. For a folder
/// that is no project's yet (`github::main_checkout`); a command run in a session's folder goes
/// by [`checkout_holding`] instead.
pub fn top_of(path: &Path) -> Option<PathBuf> {
    let path = absolute(path);
    let top = path.ancestors().find(|a| a.join(".git").symlink_metadata().is_ok() || is_git_dir(a));
    top.map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::cell::Cell;

    /// A pointer is read as git reads one: the path, then any line ends, which go. Anything git
    /// would read as another path than a trimming reader would names nothing.
    #[test]
    fn reads_pointers_as_git_reads_them() {
        let read = |b: &[u8]| pointer(b, "gitdir: ").map(<[u8]>::to_vec);
        for ok in [&b"gitdir: /a b\n"[..], b"gitdir: /a b\r\n", b"gitdir: /a b"] {
            assert_eq!(read(ok).as_deref(), Some(&b"/a b"[..]), "{ok:?}");
        }
        // Kept, as git keeps them.
        assert_eq!(read(b"gitdir: /a \n").as_deref(), Some(&b"/a "[..]));
        assert_eq!(read(b"gitdir: /a\t").as_deref(), Some(&b"/a\t"[..]));
        // Every line end at the end goes, as git takes them all off.
        for ended in [&b"gitdir: /a\n\n"[..], b"gitdir: /a\r", b"gitdir: /a\r\n\r\n", b"gitdir: /a"]
        {
            assert_eq!(read(ended).as_deref(), Some(&b"/a"[..]), "{ended:?}");
        }
        for odd in [
            &b"gitdir: /a\nX"[..],
            b"gitdir: /a\rb\n",
            b"gitdir: /a\0b\n",
            b"gitdir: \n\n",
            b"gitdir: \n",
            b"gitdir:/a\n",
            b"",
        ] {
            assert_eq!(read(odd), None, "{odd:?}");
        }
        assert_eq!(pointer(b"../..\n", ""), Some(&b"../.."[..]));
        assert_eq!(pointer(b". \n", ""), Some(&b". "[..]));
        // HEAD and a worktree record's gitdir are trimmed, as git trims them.
        let file = crate::store::scratch::dir().join("trimmed-pointer");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "ref: refs/heads/main \t\n\n").unwrap();
        assert_eq!(trimmed_in(&file, "ref: refs/heads/"), Some(PathBuf::from("main")));
        std::fs::write(&file, "ref: refs/heads/main\nX\n").unwrap();
        assert_eq!(trimmed_in(&file, "ref: refs/heads/"), None);
        // Past what's read, none either.
        let file = crate::store::scratch::dir().join("long-pointer");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let long = format!("gitdir: /{}\n", "a".repeat(usize::try_from(SMALL_FILE).unwrap()));
        std::fs::write(&file, long).unwrap();
        assert_eq!(named_in(&file, "gitdir: "), None);
    }

    /// A project's git folders, as host git is given them: resolved, and only real git folders,
    /// so a `.git` git wouldn't take never sends it looking in the folders above.
    #[test]
    fn project_folders_are_resolved_git_folders() {
        let root = crate::store::scratch::dir().join("project-folders");
        let repo = root.join("acme");
        std::fs::create_dir_all(&repo).unwrap();
        let mut init = crate::clone::tests::isolated_git();
        assert!(init.args(["init", "-q"]).arg(&repo).status().unwrap().success());
        let real = std::fs::canonicalize(repo.join(".git")).unwrap();
        let found = project_folders(&repo).unwrap();
        assert_eq!(found, Folders { git_dir: real.clone(), common: real });
        // Another user's, as git would refuse it without asking.
        OTHER_OWNER.set(Some(false));
        let e = project_folders(&repo).unwrap_err();
        OTHER_OWNER.set(None);
        assert!(e.to_string().contains("it isn't yours"), "{e}");
        std::fs::remove_file(repo.join(".git/HEAD")).unwrap();
        let e = project_folders(&repo).unwrap_err();
        assert!(e.to_string().contains("doesn't lead to a git folder"), "{e}");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Whatever a pointer holds, it's read exactly when git reads it as one path, and as git
        /// reads it: git strips every line end at the end, and nothing else. Refused, it's one git
        /// would read otherwise, or not at all. Line ends and NULs weighted in, as they're what
        /// it turns on.
        #[test]
        fn a_pointer_reads_as_git_reads_it(
            bytes in proptest::collection::vec(
                prop_oneof![Just(b'\n'), Just(b'\r'), Just(0u8), Just(b' '), any::<u8>()],
                0..24,
            ),
            prefixed in any::<bool>(),
        ) {
            let bytes = if prefixed { [b"gitdir: ".as_slice(), &bytes].concat() } else { bytes };
            let mut git = bytes.as_slice();
            while let [rest @ .., b'\n' | b'\r'] = git {
                git = rest;
            }
            let one_path = git.strip_prefix(b"gitdir: ").filter(|p| {
                !p.is_empty() && !p.iter().any(|b| matches!(b, b'\n' | b'\r' | 0))
            });
            prop_assert_eq!(pointer(&bytes, "gitdir: "), one_path);
        }
    }

    thread_local! {
        /// Set, the folders this thread runs git in count as another user's (`ours`). True also
        /// has git assume so when it's asked (`trusted`), as git's own tests do, whatever the
        /// machine's `safe.directory` says.
        pub(super) static OTHER_OWNER: Cell<Option<bool>> = const { Cell::new(None) };
        /// A shell script this thread asks in git's place whether it trusts a repository
        /// (`asker`).
        static ASK_WITH: Cell<Option<&'static str>> = const { Cell::new(None) };
    }

    /// What a test has put in git's place for `trusted`'s question, if it has: `sh -c`, which
    /// takes the arguments git would have got as the script's own and ignores them.
    pub(super) fn asker() -> Option<Command> {
        let mut sh = Command::new("sh");
        sh.args(["-c", ASK_WITH.get()?]);
        Some(sh)
    }

    const LIMIT: Duration = Duration::from_secs(60);
    const ID: &str = "-c user.name=t -c user.email=t@example.com";

    /// A folder of the test's own, resolved, as git reports paths.
    fn scratch(name: &str) -> PathBuf {
        let dir = crate::store::scratch::dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn sh(dir: &Path, script: &str) {
        let o = Command::new("sh").arg("-c").arg(script).current_dir(dir).output().unwrap();
        assert!(o.status.success(), "{script}: {}", String::from_utf8_lossy(&o.stderr));
    }

    /// What a git call printed, which must have worked.
    fn out(o: io::Result<Output>) -> String {
        let o = o.unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A repository `acme` with one commit and a worktree `acme-eng-1` beside it, in a folder of
    /// the test's own: that folder, the repository and the worktree.
    fn with_worktree(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = scratch(name);
        let script = format!(
            "git init -q -b main acme && cd acme && echo a > f && git add f && \
             git {ID} commit -q -m one && git worktree add -q -b eng-1 ../acme-eng-1"
        );
        sh(&root, &script);
        (root.clone(), root.join("acme"), root.join("acme-eng-1"))
    }

    const BRANCH: [&str; 3] = ["symbolic-ref", "--short", "HEAD"];

    /// A project's own folders are found as git finds them, whatever its layout, and a worktree
    /// made from it is then found in its records. The same once a sandboxed session's clone is
    /// recorded: the guard keeps taskman's git out of clones, never out of a sandbox-off project.
    #[test]
    fn a_projects_own_git_folders_are_found_in_every_layout() {
        let root = scratch("git-layouts");
        // `ended`'s `.git` file ends in more than one line end, `big`'s in 9 KiB of them and
        // `most`'s fills git's limit of 1 MiB; git reads each as it does one line end. `over`'s is
        // a byte longer, which git refuses. `super/sub` is a submodule, whose `.git` file names its
        // git folder relative to itself, through `..`. `through-link` is `plain` reached through a
        // link, `bare-side` a bare repository's linked worktree, `rel` a worktree whose `.git`
        // file names its record relative to itself, and `dotbare` a bare repository kept in
        // `.bare` beside a `.git` file naming it.
        let script = format!(
            "git init -q -b main plain && git -C plain {ID} commit -q --allow-empty -m one && \
             for n in apart ended big most over; do \
               git init -q -b main --separate-git-dir=\"$PWD/$n.git\" $n && \
               git -C $n {ID} commit -q --allow-empty -m one || exit 1; \
             done && \
             printf 'gitdir: %s\\r\\n\\n' \"$PWD/ended.git\" > ended/.git && \
             ends() {{ p=\"gitdir: $PWD/$1.git\"; printf %s \"$p\" > $1/.git && \
               head -c $(($2 - ${{#p}})) /dev/zero | tr '\\0' '\\n' >> $1/.git; }} && \
             ends big 9216 && ends most 1048576 && ends over 1048577 && \
             git -C plain worktree add -q -b side \"$PWD/linked\" && \
             git clone -q --bare plain bare.git && \
             git init -q -b main super && git -C super {ID} commit -q --allow-empty -m one && \
             git -C super -c protocol.file.allow=always submodule add -q \"$PWD/plain\" sub && \
             git -C super/sub checkout -q -B main && \
             ln -s plain through-link && \
             git -C bare.git worktree add -q -b bare-side \"$PWD/bare-side\" && \
             git -C plain worktree add -q -b rel \"$PWD/rel\" && \
             printf 'gitdir: ../plain/.git/worktrees/rel\\n' > rel/.git && \
             mkdir dotbare && git clone -q --bare plain dotbare/.bare && \
             printf 'gitdir: ./.bare\\n' > dotbare/.git"
        );
        sh(&root, &script);
        assert_eq!(std::fs::metadata(root.join("most/.git")).unwrap().len(), 1 << 20);
        layouts_work(&root, "eng-1");
        let clone = root.join("clones/c");
        std::fs::create_dir_all(&clone).unwrap();
        let mut r = crate::clone::tests::record(crate::clone::Stage::Ready);
        (r.path, r.real) = (clone.clone(), clone);
        crate::clone::hand_over(&[r]);
        layouts_work(&root, "eng-2");
        crate::clone::forget_guard();
    }

    /// Every layout `a_projects_own_git_folders_are_found_in_every_layout` makes runs as git runs
    /// it, and gets a worktree named after `ticket`.
    fn layouts_work(root: &Path, ticket: &str) {
        let layouts = [
            ("plain", "main"),
            ("apart", "main"),
            ("ended", "main"),
            ("big", "main"),
            ("most", "main"),
            ("linked", "side"),
            ("super/sub", "main"),
            ("through-link", "main"),
            ("bare-side", "bare-side"),
            ("rel", "rel"),
        ];
        for (name, branch) in layouts {
            let repo = root.join(name);
            assert_eq!(out(run(&repo, &BRANCH, LIMIT)), branch, "{name}");
            assert_eq!(out(run(&repo, &["status", "--porcelain"], LIMIT)), "", "{name}");
            // The git folder is the one git finds there by itself.
            let git = crate::clone::tests::isolated_git()
                .args(["rev-parse", "--absolute-git-dir"])
                .current_dir(&repo)
                .output()
                .unwrap();
            let found = PathBuf::from(String::from_utf8_lossy(&git.stdout).trim());
            let ours = &project_git_folders(&repo).unwrap()[0];
            assert_eq!(std::fs::canonicalize(ours).unwrap(), found, "{name}");
            let new = format!("{}-{ticket}", name.replace('/', "-"));
            let made = root.join(&new);
            let add = ["worktree", "add", "-q", "-b", &new, made.to_str().unwrap()];
            out(run(&repo, &add, LIMIT));
            assert_eq!(out(run_in(&repo, &made, &BRANCH, LIMIT)), new, "{name}");
            assert_eq!(checkout_holding(&repo, &made), Some(made.clone()), "{name}");
        }
        // A bare repository in `.bare`, named by the `.git` file beside it: no checkout, and
        // worktrees are made from it.
        let dotbare = root.join("dotbare");
        assert_eq!(out(run(&dotbare, &["rev-parse", "--is-bare-repository"], LIMIT)), "true");
        let new = format!("dotbare-{ticket}");
        let made = root.join(&new);
        let add = ["worktree", "add", "-q", "-b", &new, made.to_str().unwrap()];
        out(run(&dotbare, &add, LIMIT));
        assert_eq!(out(run_in(&dotbare, &made, &BRANCH, LIMIT)), new);
        // A `.git` file longer than git reads names nothing, for git and taskman alike.
        let over = root.join("over");
        let git = crate::clone::tests::isolated_git().arg("status").current_dir(&over).output();
        assert!(!git.unwrap().status.success());
        assert!(refused(&run(&over, &["status"], LIMIT).unwrap_err()));
        // A bare repository has no checkout, and worktrees are still made from it.
        let bare = root.join("bare.git");
        assert_eq!(out(run(&bare, &["rev-parse", "--is-bare-repository"], LIMIT)), "true");
        let new = format!("bare-{ticket}");
        let made = root.join(&new);
        let add = ["worktree", "add", "-q", "-b", &new, made.to_str().unwrap()];
        out(run(&bare, &add, LIMIT));
        assert_eq!(out(run_in(&bare, &made, &BRANCH, LIMIT)), new);
        // Listed with no branch for itself, as git lists it.
        let listed = listed(&bare).unwrap();
        assert_eq!((listed[0].path.clone(), listed[0].branch.clone()), (bare.clone(), None));
        assert!(listed[1..].iter().any(|w| w.branch.as_deref() == Some(new.as_str())));
        // A folder with no repository gets no git.
        let none = root.join("none");
        std::fs::create_dir_all(&none).unwrap();
        let e = run(&none, &["status"], LIMIT).unwrap_err();
        assert!(refused(&e) && e.to_string().ends_with("it isn't a git repository"), "{e}");
    }

    /// What the user's `includeIf "gitdir:"` on a path through a link sets applies to taskman's
    /// git as it did on main, before and after a clone is recorded: for a project reached through
    /// a link, as for git run there by hand (which goes by `$PWD`); and for a `.git` file naming
    /// its git folder through a link, where main gave git the folder as the file names it (git run
    /// by hand resolves it, and doesn't apply it).
    #[test]
    fn includes_by_the_git_folders_path_through_a_link_apply_as_on_main() {
        let root = scratch("git-include-link");
        let script = format!(
            "git config -f inc.cfg remote.origin.url https://example.com/acme.git && \
             mkdir real && ln -s real link && \
             git init -q -b main --separate-git-dir=\"$PWD/real/via.git\" via && \
             git -C via {ID} commit -q --allow-empty -m one && \
             printf 'gitdir: %s\\n' \"$PWD/link/via.git\" > via/.git && \
             git config -f real/via.git/config \"includeIf.gitdir:$PWD/link/via.git.path\" \
               \"$PWD/inc.cfg\" && \
             mkdir real2 && ln -s real2 link2 && git init -q -b main real2/acme && \
             git -C real2/acme {ID} commit -q --allow-empty -m one && \
             git config -f real2/acme/.git/config \"includeIf.gitdir:$PWD/link2/acme/.git.path\" \
               \"$PWD/inc.cfg\" && \
             cd link2/acme && test \"$(git config remote.origin.url)\" = \
               https://example.com/acme.git"
        );
        sh(&root, &script);
        let url = ["config", "remote.origin.url"];
        let check = || {
            for project in [root.join("via"), root.join("link2/acme")] {
                let got = out(run(&project, &url, LIMIT));
                assert_eq!(got, "https://example.com/acme.git", "{}", project.display());
            }
        };
        check();
        let clone = root.join("clones/c");
        std::fs::create_dir_all(&clone).unwrap();
        let mut r = crate::clone::tests::record(crate::clone::Stage::Ready);
        (r.path, r.real) = (clone.clone(), clone);
        crate::clone::hand_over(&[r]);
        check();
        crate::clone::forget_guard();
    }

    /// A folder git couldn't take for a repository is plain: no `.git`, and no `HEAD`, or no
    /// `refs` and no `commondir`. One with `HEAD` and either, or a `.git`, isn't, nor is one
    /// whose entries can't be looked at.
    #[test]
    fn a_folder_git_cant_take_for_a_repository_is_plain() {
        let root = scratch("plain-folders");
        let at = |name: &str, entries: &[&str]| {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for e in entries {
                match e.strip_suffix('/') {
                    Some(folder) => std::fs::create_dir(dir.join(folder)).unwrap(),
                    None => std::fs::write(dir.join(e), "ref: refs/heads/main\n").unwrap(),
                }
            }
            dir
        };
        assert!(plain_folder(&at("empty", &[])));
        assert!(plain_folder(&at("notes", &["drafts/", "refs/"])));
        assert!(plain_folder(&at("no-head", &["objects/", "refs/"])));
        assert!(plain_folder(&at("no-refs", &["HEAD", "objects/"])));
        assert!(!plain_folder(&at("objects-elsewhere", &["HEAD", "refs/"])));
        assert!(!plain_folder(&at("bare", &["HEAD", "objects/", "refs/"])));
        // A worktree's record: git takes its objects and refs from the folder `commondir` names.
        let record = at("record", &["HEAD"]);
        std::fs::write(record.join("commondir"), "../bare\n").unwrap();
        assert!(!plain_folder(&record), "HEAD and commondir, which git takes for a git folder");
        // With no HEAD, a commondir decides nothing.
        let headless = at("headless-record", &["refs/"]);
        std::fs::write(headless.join("commondir"), "../bare\n").unwrap();
        assert!(plain_folder(&headless));
        assert!(!plain_folder(&at("checkout", &[".git/", "drafts/"])));
        assert!(!plain_folder(&at("git-file", &[".git"])));
        assert!(!plain_folder(&root.join("missing")));
        // Root looks into any folder, so only someone else is kept out of one.
        // SAFETY: takes nothing and can't fail.
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let shut = at("shut", &["refs/"]);
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o600)).unwrap();
            let plain = plain_folder(&shut);
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(!plain, "a folder that can't be looked into was taken as plain");
        }
    }

    /// A `.git` file whose path goes into a sandboxed session's clone and out again through `..`,
    /// written or through a link, gets no git: git walks the part in the clone as written, which
    /// the session could make a link between taskman's check and git's open, though the whole
    /// leads outside it.
    #[test]
    fn a_git_folder_written_through_a_clone_gets_no_git() {
        let root = scratch("git-through-clone");
        let script = format!(
            "mkdir -p clones/c/x && \
             git init -q -b main --separate-git-dir=\"$PWD/apart.git\" apart && \
             git -C apart {ID} commit -q --allow-empty -m one && \
             printf 'gitdir: %s\\n' \"$PWD/clones/c/x/../../../apart.git\" > apart/.git"
        );
        sh(&root, &script);
        let apart = root.join("apart");
        assert_eq!(out(run(&apart, &BRANCH, LIMIT)), "main", "no clone recorded");
        let clone = root.join("clones/c");
        let mut r = crate::clone::tests::record(crate::clone::Stage::Ready);
        (r.path, r.real) = (clone.clone(), clone);
        crate::clone::hand_over(&[r]);
        let e = run(&apart, &BRANCH, LIMIT).unwrap_err();
        assert!(refused(&e) && e.to_string().contains("own clone"), "{e}");
        assert!(project_folders(&apart).is_err());
        // Out of a folder of the user's first, then through the clone and out again: each part
        // before a `..` counts.
        let twice = format!("gitdir: {}/x/../clones/c/x/../../../apart.git\n", root.display());
        std::fs::create_dir_all(root.join("x")).unwrap();
        std::fs::write(apart.join(".git"), twice).unwrap();
        let e = run(&apart, &BRANCH, LIMIT).unwrap_err();
        assert!(refused(&e) && e.to_string().contains("own clone"), "{e}");
        // Out of a folder of the user's, then into the clone through a link the session made
        // there, which leads out again: the part after the last `..` counts as written too.
        std::os::unix::fs::symlink(&root, root.join("clones/c/sub")).unwrap();
        let after = format!("gitdir: {}/x/../clones/c/sub/apart.git\n", root.display());
        std::fs::write(apart.join(".git"), after).unwrap();
        let e = run(&apart, &BRANCH, LIMIT).unwrap_err();
        assert!(refused(&e) && e.to_string().contains("own clone"), "{e}");
        // A link of the user's whose target goes through the clone and out with `..`: for the
        // git folder the `.git` file names, and for the project's folder itself.
        std::fs::write(apart.join(".git"), format!("gitdir: {}/apart.git\n", root.display()))
            .unwrap();
        assert_eq!(out(run(&apart, &BRANCH, LIMIT)), "main", "nothing through the clone");
        std::os::unix::fs::symlink("clones/c/x/../../../apart.git", root.join("via.git")).unwrap();
        std::fs::write(apart.join(".git"), format!("gitdir: {}/via.git\n", root.display()))
            .unwrap();
        let e = run(&apart, &BRANCH, LIMIT).unwrap_err();
        assert!(refused(&e) && e.to_string().contains("own clone"), "{e}");
        std::fs::write(apart.join(".git"), format!("gitdir: {}/apart.git\n", root.display()))
            .unwrap();
        std::os::unix::fs::symlink(root.join("clones/c/x/../../../apart"), root.join("via"))
            .unwrap();
        let e = run(&root.join("via"), &BRANCH, LIMIT).unwrap_err();
        assert!(refused(&e) && e.to_string().contains("own clone"), "{e}");
        // A link that goes around it is fine.
        std::os::unix::fs::symlink("x/../apart", root.join("around")).unwrap();
        assert_eq!(out(run(&root.join("around"), &BRANCH, LIMIT)), "main");
        crate::clone::forget_guard();
        assert_eq!(out(run(&apart, &BRANCH, LIMIT)), "main", "with no clone recorded");
    }

    /// A ticket's worktree is found in its repository's records. Its own `.git` file, which its
    /// session can write, names a folder whose configuration git would run a command from.
    #[test]
    fn a_worktrees_own_git_file_decides_nothing() {
        let (root, repo, wt) = with_worktree("git-pointer");
        trap::point(&wt, &root);
        assert_eq!(out(run_in(&repo, &wt, &BRANCH, LIMIT)), "eng-1");
        out(run_in(&repo, &wt, &["status", "--porcelain"], LIMIT));
        assert!(trap::sprung(&root).is_empty(), "{:?}", trap::sprung(&root));
        // Git left to find the folder follows the file, and runs the command.
        trap::spring(&wt);
        assert_eq!(trap::sprung(&root), ["ran-pointed-fsmonitor"]);
    }

    #[test]
    fn a_worktree_no_record_names_gets_no_git() {
        let (root, repo, wt) = with_worktree("git-unrecorded");
        // Its record names another folder now, while its own `.git` file still leads there.
        let record = repo.join(".git/worktrees/acme-eng-1");
        let elsewhere = format!("{}\n", root.join("elsewhere/.git").display());
        std::fs::write(record.join("gitdir"), elsewhere).unwrap();
        let e = command_in(&repo, &wt).unwrap_err();
        let text = e.to_string();
        assert!(refused(&e), "{text}");
        assert!(text.starts_with("git isn't run in "), "{text}");
        assert!(text.contains("acme has no worktree record that names it"), "{text}");
        // A refusal is shown as it is; anything else as git not having run.
        assert_eq!(why(&e), text);
        assert_eq!(why(&io::Error::other("no such program")), "could not run git: no such program");
        assert!(refused(&run_in(&repo, &wt, &["status"], LIMIT).unwrap_err()));
        assert_eq!(checkout_holding(&repo, &wt), None);
        // Nor does a folder that's gone, or one that was never the repository's.
        for dir in [root.join("gone"), root.clone()] {
            assert!(refused(&command_in(&repo, &dir).unwrap_err()), "{}", dir.display());
        }
        // The project's own checkout is as it was.
        assert_eq!(out(run(&repo, &BRANCH, LIMIT)), "main");
    }

    /// Once `extensions.worktreeConfig` is on, git reads a `config.worktree` from the git folder
    /// it's given, the main checkout's or a worktree's record. taskman's own calls run neither
    /// helper it names for them.
    #[test]
    fn a_config_worktree_runs_no_helper_of_taskmans_calls() {
        let (root, repo, wt) = with_worktree("git-config-worktree");
        let signed = trap::signed_commit(&wt);
        trap::worktree_config(&repo, &repo.join(".git"), &root, "main");
        trap::worktree_config(&repo, &repo.join(".git/worktrees/acme-eng-1"), &root, "linked");
        let log = ["log", "--format=%x00%H", "--name-only", "-z", "-1", signed.as_str()];
        for dir in [&repo, &wt] {
            sh(dir, "touch f");
            out(run_in(&repo, dir, &["status", "--porcelain"], LIMIT));
            out(run_in(&repo, dir, &["ls-files", "-z", "-v", "-s"], LIMIT));
            out(run_in(&repo, dir, &log, LIMIT));
        }
        assert!(trap::sprung(&root).is_empty(), "{:?}", trap::sprung(&root));
        // Git as a user runs it does run them.
        trap::spring(&repo);
        trap::spring(&wt);
        let plain = Command::new("git").arg("-C").arg(&wt).args(log).output().unwrap();
        assert!(plain.status.success(), "{}", String::from_utf8_lossy(&plain.stderr));
        let ran = trap::sprung(&root);
        assert_eq!(ran, ["ran-linked-fsmonitor", "ran-linked-gpg", "ran-main-fsmonitor"]);
    }

    /// Naming git's folder skips its question of who owns the repository, so taskman asks it.
    #[test]
    fn folders_that_arent_the_users_need_gits_own_yes() {
        let (root, repo, wt) = with_worktree("git-owner");
        // Another user's, by git's own reckoning: it refuses, so taskman's call does. A git from
        // before it asked the question (2.35.2) has nothing to refuse with, and none to skip.
        let asks = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--git-dir"])
            .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        if !asks.status.success() {
            OTHER_OWNER.set(Some(true));
            let e = run_in(&repo, &wt, &["status"], LIMIT).unwrap_err();
            assert!(refused(&e), "{e}");
            assert!(e.to_string().contains("isn't yours, and git won't run there ("), "{e}");
            assert!(refused(&run(&repo, &["status"], LIMIT).unwrap_err()));
        }
        // Where git agrees, as with a `safe.directory` of the user's, the call goes ahead.
        OTHER_OWNER.set(Some(false));
        assert_eq!(out(run_in(&repo, &wt, &BRANCH, LIMIT)), "eng-1");
        assert_eq!(out(run(&repo, &BRANCH, LIMIT)), "main");
        // But not when the worktree's own `.git` leads git somewhere its records don't; asking
        // ran nothing.
        trap::point(&wt, &root);
        let e = run_in(&repo, &wt, &["status"], LIMIT).unwrap_err();
        assert!(refused(&e) && e.to_string().contains("leads somewhere"), "{e}");
        assert!(trap::sprung(&root).is_empty(), "{:?}", trap::sprung(&root));
        OTHER_OWNER.set(None);
    }

    /// A caller's limit is for the whole call, the question to git included: a hook has a few
    /// seconds for everything it does.
    #[test]
    fn asking_git_counts_against_the_callers_time() {
        let (_, repo, wt) = with_worktree("git-ask-limit");
        OTHER_OWNER.set(Some(false));
        ASK_WITH.set(Some("exec sleep 30"));
        let started = Instant::now();
        let e = run_in(&repo, &wt, &["status"], Duration::from_millis(300)).unwrap_err();
        let took = started.elapsed();
        ASK_WITH.set(None);
        OTHER_OWNER.set(None);
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    /// A project can be a linked worktree itself, and a ticket's session can land in the
    /// repository's main checkout, its branch being checked out there. That folder is in no
    /// record under `worktrees/`, and is found as the one whose `.git` is the common folder.
    #[test]
    fn a_project_that_is_a_linked_worktree_reaches_the_main_checkout() {
        let (_, repo, wt) = with_worktree("git-linked-project");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        // The worktree is the project; the main checkout is where a ticket's session runs.
        assert_eq!(out(run_in(&wt, &repo, &BRANCH, LIMIT)), "main");
        assert_eq!(out(run(&wt, &BRANCH, LIMIT)), "eng-1");
        assert_eq!(checkout_holding(&wt, &repo.join("src")), Some(repo.clone()));
        assert_eq!(checkout_holding(&wt, &wt), Some(wt.clone()));
        let listed: Vec<PathBuf> = listed(&wt).unwrap().into_iter().map(|w| w.path).collect();
        assert_eq!(listed, [repo, wt]);
    }

    /// A linked-worktree project's common folder is where git keeps its record, not what the
    /// record's own `commondir` says: that file sits beside every other record, where any of the
    /// repository's sessions can write it.
    #[test]
    fn a_linked_worktree_projects_common_folder_is_where_its_record_is() {
        let (root, repo, wt) = with_worktree("git-linked-common");
        let record = repo.join(".git/worktrees/acme-eng-1");
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(record.join("commondir"), format!("{}\n", elsewhere.display())).unwrap();
        let env = |dir: &Path| {
            let cmd = command_in(&wt, dir).unwrap();
            let get = |name: &str| {
                let var = cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new(name));
                var.and_then(|(_, v)| v).map(PathBuf::from)
            };
            (get("GIT_DIR"), get("GIT_COMMON_DIR"))
        };
        // The project itself: its record, with the repository's own common folder named, as the
        // record's pointer leads elsewhere.
        assert_eq!(env(&wt), (Some(record.clone()), Some(repo.join(".git"))));
        // And the main checkout is still found from it.
        assert_eq!(env(&repo).0, Some(repo.join(".git")));
        assert_eq!(checkout_holding(&wt, &repo), Some(repo.clone()));
    }

    /// A submodule's `.git` file names a folder under the outer repository's `.git/modules`,
    /// which is no worktree's record: the submodule is its own repository, with no other common
    /// folder, wherever it sits, also under a folder named `worktrees`.
    #[test]
    fn a_submodule_as_a_project_is_its_own_repository() {
        let root = scratch("git-submodule-project");
        let script = format!(
            "git init -q -b main lib && git -C lib {ID} commit -q --allow-empty -m lib && \
             git init -q -b main outer && cd outer && \
             git -c protocol.file.allow=always submodule -q add ../lib sub && \
             git -c protocol.file.allow=always submodule -q add ../lib worktrees/lib && \
             git {ID} commit -q -m subs"
        );
        sh(&root, &script);
        for at in ["outer/sub", "outer/worktrees/lib"] {
            let sub = root.join(at);
            let want = Command::new("git").arg("-C").arg(&sub).args(["rev-parse", "HEAD"]).output();
            let want = String::from_utf8_lossy(&want.unwrap().stdout).trim().to_string();
            assert_eq!(out(run(&sub, &["rev-parse", "HEAD"], LIMIT)), want, "{at}");
            let cmd = command(&sub).unwrap();
            let common = cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new("GIT_COMMON_DIR"));
            assert_eq!(common.and_then(|(_, v)| v), None, "{at}");
        }
    }

    /// A repository whose `.git` is a link to a folder beside it: from a linked-worktree
    /// project, its folder is still the main checkout, as git has it.
    #[test]
    fn a_main_checkout_whose_git_is_a_link_is_found() {
        let (_, repo, wt) = with_worktree("git-linked-dot-git");
        sh(&repo, "mv .git .git-real && ln -s .git-real .git");
        assert_eq!(out(run_in(&wt, &repo, &BRANCH, LIMIT)), "main");
        assert_eq!(checkout_holding(&wt, &repo), Some(repo.clone()));
        assert_eq!(listed(&wt).unwrap()[0].path, repo);
    }

    /// The main checkout comes before the records: one planted to name its folder doesn't
    /// decide which git folder it gets.
    #[test]
    fn the_main_checkout_comes_before_any_record_naming_it() {
        let (_, repo, wt) = with_worktree("git-main-first");
        let planted = repo.join(".git/worktrees/aaa-planted");
        std::fs::create_dir_all(&planted).unwrap();
        std::fs::write(planted.join("gitdir"), format!("{}\n", repo.join(".git").display()))
            .unwrap();
        let cmd = command_in(&wt, &repo).unwrap();
        let dir = cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new("GIT_DIR"));
        assert_eq!(dir.and_then(|(_, v)| v).map(PathBuf::from), Some(repo.join(".git")));
        assert_eq!(listed(&wt).unwrap()[0].path, repo);
    }

    /// `ours` with the user given: a path's own owner, by git's rule.
    #[test]
    fn a_path_is_its_owners_by_gits_rule() {
        use std::os::unix::fs::MetadataExt;
        let dir = scratch("git-ours");
        let mine = std::fs::symlink_metadata(&dir).unwrap().uid();
        assert!(ours_as(&dir, mine, None));
        assert!(!ours_as(&dir, mine + 1, None));
        assert!(!ours_as(&dir, mine + 1, Some(mine)), "only root goes by sudo's user");
        if mine != 0 {
            assert!(ours_as(&dir, 0, Some(mine)), "root, for the user who ran sudo");
            assert!(!ours_as(&dir, 0, None));
            assert!(!ours_as(&dir, 0, Some(mine + 1)));
        }
        assert!(!ours_as(&dir.join("gone"), mine, None), "a path that isn't there is no one's");
    }

    /// The paths whose owner git looks at, as its setup.c does: the folder, resolved; its `.git`
    /// itself, a link not followed; the git folder, resolved.
    #[test]
    fn looks_at_the_owners_git_looks_at() {
        let (root, repo, wt) = with_worktree("git-owners");
        // The project reached through a link, its `.git` a link to a folder beside it.
        sh(&repo, "mv .git ../acme.git && ln -s ../acme.git .git");
        let through = root.join("through");
        std::os::unix::fs::symlink(&repo, &through).unwrap();
        let own = own_folders(&through).unwrap();
        assert_eq!(
            owners_looked_at(&own),
            [repo.clone(), repo.join(".git"), root.join("acme.git")],
            "the checkout resolved, the link itself, where it leads"
        );
        // A worktree: its `.git` file, and the record it names.
        let found = Found {
            git_dir: root.join("acme.git/worktrees/acme-eng-1"),
            common: root.join("acme.git"),
            checkout: Some(wt.clone()),
        };
        assert_eq!(
            owners_looked_at(&found),
            [wt.clone(), wt.join(".git"), root.join("acme.git/worktrees/acme-eng-1")]
        );
        assert!(owners_looked_at(&Found { checkout: Some(root.join("gone")), ..found }).is_empty());
    }

    /// What taskman reads of the repository's folders is what git would list, branches and
    /// locks included.
    #[test]
    fn lists_the_checkouts_as_git_does() {
        let (root, repo, wt) = with_worktree("git-listed");
        let script = format!(
            "git worktree add -q --detach '{root}/detached' && \
             git worktree add -q -b eng-3 '{root}/locked' && \
             git worktree lock --reason 'on a stick' '{root}/locked' && \
             git worktree add -q -b eng-4 '{root}/plain-lock' && \
             git worktree lock '{root}/plain-lock'",
            root = root.display()
        );
        sh(&repo, &script);
        let git = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        let git = crate::github::parse_worktrees(&String::from_utf8_lossy(&git.stdout));
        let ours = listed(&repo).unwrap();
        let key = |w: &crate::github::Worktree| {
            (std::fs::canonicalize(&w.path).unwrap(), w.branch.clone(), w.locked.clone())
        };
        let mut want: Vec<_> = git.iter().map(key).collect();
        let mut got: Vec<_> = ours.iter().map(key).collect();
        // The main checkout first, as git has it; the rest in any order.
        assert_eq!(got[0], want[0]);
        want.sort();
        got.sort();
        assert_eq!(got, want);
        assert_eq!(ours.len(), 5, "{ours:?}");
        assert!(ours.iter().any(|w| w.path == wt && w.branch.as_deref() == Some("eng-1")));
        assert_eq!(listed(&root), None);
    }

    /// A named pipe put in place of a file git keeps beside a repository holds nothing up: a
    /// record's `gitdir` or `commondir`, a project's `.git` file.
    #[test]
    fn a_pipe_in_place_of_a_pointer_holds_nothing_up() {
        let (root, repo, wt) = with_worktree("git-pipes");
        let record = repo.join(".git/worktrees/acme-eng-1");
        let fifo = |at: &Path| {
            let _ = std::fs::remove_file(at);
            let path = std::ffi::CString::new(at.to_str().unwrap()).unwrap();
            // SAFETY: a NUL-terminated path of the test's own.
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        };
        let (other, plain) = (root.join("other"), root.join("plain"));
        std::fs::create_dir_all(&other).unwrap();
        sh(
            &root,
            &format!(
                "git init -q -b main plain && git -C plain {ID} commit -q --allow-empty -m one"
            ),
        );
        let looked = std::thread::spawn({
            let (repo, wt, record, other, plain) =
                (repo.clone(), wt.clone(), record.clone(), other.clone(), plain.clone());
            move || {
                // In place of the record's `commondir`: git is told the common folder.
                fifo(&record.join("commondir"));
                let cmd = command_in(&repo, &wt).unwrap();
                let common =
                    cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new("GIT_COMMON_DIR"));
                let named = common.and_then(|(_, v)| v).map(PathBuf::from);
                // In place of its `gitdir`, holding what the file held: still no record names the
                // worktree, as only a regular file is read.
                fifo(&record.join("gitdir"));
                // The contents stay in the pipe, kept by a reader of the test's own, with no
                // writer left: a read gets them, then the end.
                let mut writer = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(record.join("gitdir"))
                    .unwrap();
                let _keeps = {
                    use std::os::unix::fs::OpenOptionsExt;
                    let mut keep = std::fs::OpenOptions::new();
                    keep.read(true).custom_flags(libc::O_NONBLOCK);
                    keep.open(record.join("gitdir")).unwrap()
                };
                let pointer = format!("{}\n", wt.join(".git").display());
                std::io::Write::write_all(&mut writer, pointer.as_bytes()).unwrap();
                drop(writer);
                let no_record = command_in(&repo, &wt).map(|_| ()).map_err(|e| refused(&e));
                let holding = checkout_holding(&repo, &wt);
                let names: Vec<PathBuf> =
                    listed(&repo).unwrap().into_iter().map(|w| w.path).collect();
                // In place of a project's `.git` file.
                fifo(&other.join(".git"));
                let pipe_dot = command(&other).map(|_| ()).map_err(|e| refused(&e));
                // A git folder's `HEAD`: no branch.
                fifo(&plain.join(".git/HEAD"));
                let branch = listed(&plain).unwrap()[0].branch.clone();
                (named, no_record, holding, names, pipe_dot, branch)
            }
        });
        let started = Instant::now();
        while !looked.is_finished() {
            assert!(started.elapsed() < Duration::from_secs(20), "waited on a pipe");
            std::thread::sleep(Duration::from_millis(20));
        }
        let (named, no_record, holding, names, pipe_dot, branch) = looked.join().unwrap();
        assert_eq!(named, Some(repo.join(".git")));
        assert_eq!(no_record, Err(true));
        assert_eq!(holding, None);
        assert_eq!(names, [repo]);
        assert_eq!(pipe_dot, Err(true));
        assert_eq!(branch, None);
    }

    /// git's rule for whose a repository is, which `ours` applies to what it looks at.
    #[test]
    fn a_repository_is_its_owners_and_for_root_also_sudos_user() {
        assert!(owned(1000, 1000, None));
        assert!(!owned(1001, 1000, None));
        // Another's, though their name is in SUDO_UID: only root goes by it.
        assert!(!owned(1001, 1000, Some(1001)));
        assert!(!owned(0, 1000, None));
        assert!(owned(0, 0, None));
        assert!(owned(1000, 0, Some(1000)));
        assert!(!owned(1001, 0, Some(1000)));
        assert!(!owned(1000, 0, None));
    }

    /// git's answer must name folders that are there: two that can't be resolved aren't the
    /// folders taskman found, even if those can't be resolved either.
    #[test]
    fn an_answer_naming_no_folder_is_no_yes() {
        let found = Found {
            git_dir: "/nonexistent-git-dir".into(),
            common: "/nonexistent-common".into(),
            checkout: None,
        };
        OTHER_OWNER.set(Some(false));
        ASK_WITH.set(Some("echo /nonexistent-git-dir; echo /nonexistent-common"));
        let e = trusted(&found, LIMIT).unwrap_err();
        ASK_WITH.set(None);
        OTHER_OWNER.set(None);
        assert!(refused(&e) && e.to_string().contains("leads somewhere"), "{e}");
    }

    #[test]
    fn finds_the_checkout_a_folder_is_in_without_asking_git_there() {
        let (root, repo, wt) = with_worktree("git-holding");
        let deep = wt.join("src/deep");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        // A worktree inside the checkout is its own, not the checkout's.
        sh(&repo, "git worktree add -q -b eng-2 .claude/worktrees/eng-2");
        let inside = repo.join(".claude/worktrees/eng-2");
        assert_eq!(checkout_holding(&repo, &repo.join("docs")), Some(repo.clone()));
        assert_eq!(checkout_holding(&repo, &deep), Some(wt.clone()));
        assert_eq!(checkout_holding(&repo, &inside), Some(inside.clone()));
        assert_eq!(checkout_holding(&repo, &root), None);
        assert_eq!(checkout_holding(&root, &repo), None);
        // The worktree's own `.git` file has no say in it.
        trap::point(&wt, &root);
        assert_eq!(checkout_holding(&repo, &deep), Some(wt.clone()));
        // For a folder that is no project's yet: the nearest with a `.git`, or a git folder.
        assert_eq!(top_of(&repo.join("docs")), Some(repo.clone()));
        assert_eq!(top_of(&deep), Some(wt.clone()));
        assert_eq!(top_of(&repo.join(".git/objects")), Some(repo.join(".git")));
    }

    /// Git inherits where a repository is from variables taskman may have been started with; its
    /// own calls name the git folder instead, so a stray `GIT_DIR` points them nowhere else. The
    /// common folder is named only when the record's own pointer leads elsewhere, and the
    /// checkout never: what's named reaches the repository's hooks.
    #[test]
    fn names_the_git_folder_and_no_more_than_git_needs() {
        let (root, repo, wt) = with_worktree("git-env");
        let record = repo.join(".git/worktrees/acme-eng-1");
        let env = |name: &str| {
            let cmd = command_in(&repo, &wt).unwrap();
            let var = cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new(name));
            var.map(|(_, v)| v.map(PathBuf::from))
        };
        assert_eq!(env("GIT_DIR"), Some(Some(record.clone())));
        let unset = ["GIT_COMMON_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_NAMESPACE"];
        for var in unset {
            assert_eq!(env(var), Some(None), "{var} named or inherited");
        }
        // Before whatever the caller adds, so no configuration file has the last word on them.
        let cmd = command_in(&repo, &wt).unwrap();
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args[2..], ["-c", "core.fsmonitor=false", "-c", "log.showSignature=false"]);
        // The record's `commondir` naming another folder, or gone: then git is told.
        let elsewhere = format!("{}\n", root.join("elsewhere").display());
        std::fs::write(record.join("commondir"), elsewhere).unwrap();
        assert_eq!(env("GIT_COMMON_DIR"), Some(Some(repo.join(".git"))));
        std::fs::remove_file(record.join("commondir")).unwrap();
        assert_eq!(env("GIT_COMMON_DIR"), Some(Some(repo.join(".git"))));
        // And one added to the project's own `.git` folder, which has none.
        let own = |name: &str| {
            let cmd = command(&repo).unwrap();
            let var = cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new(name));
            var.map(|(_, v)| v.map(PathBuf::from))
        };
        assert_eq!(own("GIT_COMMON_DIR"), Some(None));
        std::fs::write(repo.join(".git/commondir"), format!("{}\n", root.display())).unwrap();
        assert_eq!(own("GIT_COMMON_DIR"), Some(Some(repo.join(".git"))));
        assert_eq!(own("GIT_DIR"), Some(Some(repo.join(".git"))));
    }

    /// `git status` refreshes the index and, left to itself, writes it back under `index.lock`:
    /// one stopped there leaves the lock, which fails the session's next commit. taskman's git
    /// takes no such lock, so the index stays as it was.
    #[test]
    fn a_status_never_writes_the_index_back() {
        let dir = crate::store::scratch::dir().join("git-locks");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A committed file that looks changed (its time moved) and isn't: what a status refreshes.
        let script = "git init -q -b main . && echo a > f && git add f && \
                      git -c user.name=t -c user.email=t@example.com commit -q -m one && \
                      touch -t 200101010000 f";
        let o = Command::new("sh").arg("-c").arg(script).current_dir(&dir).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let index = dir.join(".git/index");
        let before = std::fs::read(&index).unwrap();
        let out = run(&dir, &["status", "--porcelain"], Duration::from_secs(60)).unwrap();
        assert!(out.status.success() && out.stdout.is_empty());
        assert_eq!(std::fs::read(&index).unwrap(), before);
        // Left to itself, the same status does write it.
        let plain = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["status", "--porcelain"])
            .env_remove("GIT_OPTIONAL_LOCKS")
            .output()
            .unwrap();
        assert!(plain.status.success());
        assert_ne!(std::fs::read(&index).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// For tests of what git may be made to run: a repository inside a worktree, as a session can make
/// one, whose own configuration names commands that leave a mark when git looks at its files.
#[cfg(test)]
pub(crate) mod trap {
    use std::path::Path;
    use std::process::Command;

    /// Makes a repository at `at` holding one committed file, since edited, and configured to run
    /// a command of its own whenever git looks at what changed there: a file monitor
    /// (`core.fsmonitor`) and a clean filter, each leaving a file in `marks`. Adding it to the
    /// repository around it is the caller's.
    pub fn plant(at: &Path, marks: &Path) {
        let (at, marks) = (at.display(), marks.display());
        let id = "-c user.name=t -c user.email=t@example.com";
        let script = format!(
            "mkdir -p '{at}' && cd '{at}' && git init -q . && echo a > f && git add f && \
             git {id} commit -q -m nested && \
             git config core.fsmonitor \"touch '{marks}/ran-fsmonitor'; false\" && \
             git config filter.trap.clean \"touch '{marks}/ran-filter'; cat\" && \
             echo '* filter=trap' > .gitattributes && echo b > f"
        );
        let o = Command::new("sh").arg("-c").arg(&script).output().unwrap();
        assert!(o.status.success(), "{script}: {}", String::from_utf8_lossy(&o.stderr));
    }

    /// A common git folder made beside the repository at `repo`: the same objects and refs, with a
    /// configuration whose file monitor, clean filter (`trap`), remote and ssh command each leave
    /// a mark in `marks`. Git that takes it for the repository's runs them.
    fn fake_common(repo: &Path, marks: &Path) -> std::path::PathBuf {
        let (git, marks) = (repo.join(".git"), marks.display());
        let fake = repo.with_extension("fake-common");
        std::fs::create_dir_all(&fake).unwrap();
        for name in ["objects", "refs", "logs", "info", "hooks", "worktrees", "packed-refs", "HEAD"]
        {
            if git.join(name).exists() {
                std::os::unix::fs::symlink(git.join(name), fake.join(name)).unwrap();
            }
        }
        let origin = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["remote", "get-url", "origin"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let config = format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\
             \tfsmonitor = \"touch '{marks}/ran-redirected-fsmonitor'; false\"\n\
             \tsshCommand = \"touch '{marks}/ran-redirected-ssh'; ssh\"\n\
             [filter \"trap\"]\n\tclean = \"touch '{marks}/ran-redirected-filter'; cat\"\n\
             [remote \"origin\"]\n\turl = {origin}\n\
             \tfetch = +refs/heads/*:refs/remotes/origin/*\n\
             \tuploadpack = touch '{marks}/ran-redirected-upload-pack'; git-upload-pack\n"
        );
        std::fs::write(fake.join("config"), config).unwrap();
        fake
    }

    /// Points the git folder of the repository at `repo` (its main checkout's `.git`) at a common
    /// folder made beside it (`fake_common`), as a session that can write that folder can by
    /// writing `.git/commondir`. Git that follows the pointer runs its commands.
    pub fn redirect(repo: &Path, marks: &Path) {
        let fake = fake_common(repo, marks);
        std::fs::write(repo.join(".git/commondir"), format!("{}\n", fake.display())).unwrap();
    }

    /// As [`redirect`], for the record of the worktree `name` of the repository at `repo`: its
    /// `commondir`, which git run in that worktree follows.
    pub fn redirect_record(repo: &Path, name: &str, marks: &Path) {
        let fake = fake_common(repo, marks);
        let record = repo.join(".git/worktrees").join(name);
        std::fs::write(record.join("commondir"), format!("{}\n", fake.display())).unwrap();
    }

    /// Runs git in the main checkout at `repo` as a user would, following its pointer files:
    /// what a test of taskman's own calls checks `redirect` against.
    pub fn follow(repo: &Path) {
        for args in [&["status", "--porcelain"][..], &["fetch", "--quiet", "origin"]] {
            let _ = Command::new("git").arg("-C").arg(repo).args(args).output();
        }
    }

    /// Rewrites the `.git` file of the worktree at `worktree`, as its session can, to name the git
    /// folder of a repository made in `marks`, whose configuration has a file monitor that leaves
    /// a mark there. Git that goes by the file runs it on `status`.
    pub fn point(worktree: &Path, marks: &Path) {
        let script = format!(
            "git init -q pointed && git -C pointed -c user.name=t -c user.email=t@example.com \
             commit -q --allow-empty -m other && git -C pointed config core.fsmonitor \
             \"touch '{}/ran-pointed-fsmonitor'; false\"",
            marks.display()
        );
        let o = Command::new("sh").arg("-c").arg(&script).current_dir(marks).output().unwrap();
        assert!(o.status.success(), "{script}: {}", String::from_utf8_lossy(&o.stderr));
        let pointer = format!("gitdir: {}\n", marks.join("pointed/.git").display());
        std::fs::write(worktree.join(".git"), pointer).unwrap();
    }

    /// Turns `extensions.worktreeConfig` on in the repository at `repo` and writes a
    /// `config.worktree` into `git_dir`, its own git folder or a worktree's record: a file monitor
    /// and a signature checker, each leaving a mark named after `name` in `marks`.
    pub fn worktree_config(repo: &Path, git_dir: &Path, marks: &Path, name: &str) {
        use std::os::unix::fs::PermissionsExt;
        let on = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["config", "extensions.worktreeConfig", "true"])
            .output()
            .unwrap();
        assert!(on.status.success(), "{}", String::from_utf8_lossy(&on.stderr));
        let marks = marks.display();
        let gpg = git_dir.join("trap-gpg");
        std::fs::write(&gpg, format!("#!/bin/sh\ntouch '{marks}/ran-{name}-gpg'\nexit 1\n"))
            .unwrap();
        std::fs::set_permissions(&gpg, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = format!(
            "[core]\n\tfsmonitor = \"touch '{marks}/ran-{name}-fsmonitor'; false\"\n\
             [log]\n\tshowSignature = true\n[gpg]\n\tprogram = {}\n",
            gpg.display()
        );
        std::fs::write(git_dir.join("config.worktree"), config).unwrap();
    }

    /// Writes a commit on top of the one checked out in `dir` that carries a signature, so a
    /// `log` told to check signatures has one to run its checker on. Its id.
    pub fn signed_commit(dir: &Path) -> String {
        use std::io::Write;
        use std::process::Stdio;
        let git = |args: &[&str], input: &str| {
            let mut git = Command::new("git");
            git.arg("-C").arg(dir).args(args).stdin(Stdio::piped()).stdout(Stdio::piped());
            let mut child = git.spawn().unwrap();
            child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
            let o = child.wait_with_output().unwrap();
            assert!(o.status.success(), "git {args:?}");
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let tree = git(&["rev-parse", "HEAD^{tree}"], "");
        let parent = git(&["rev-parse", "HEAD"], "");
        let who = "t <t@example.com> 1 +0000";
        let commit = format!(
            "tree {tree}\nparent {parent}\nauthor {who}\ncommitter {who}\n\
             gpgsig -----BEGIN PGP SIGNATURE-----\n \n fake\n\
             \x20-----END PGP SIGNATURE-----\n\nsigned\n"
        );
        git(&["hash-object", "-t", "commit", "-w", "--stdin"], &commit)
    }

    /// Which of the planted commands ran, by the marks they left in `marks`.
    pub fn sprung(marks: &Path) -> Vec<String> {
        let mut ran: Vec<String> = std::fs::read_dir(marks)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("ran-"))
            .collect();
        ran.sort();
        ran
    }

    /// Runs git in `worktree` the way that looks inside a repository recorded there, which runs
    /// what `plant` configured: what a test of taskman's own calls checks them against, so it
    /// fails if the trap stops working rather than pass for nothing.
    pub fn spring(worktree: &Path) {
        let _ = Command::new("git")
            .arg("-C")
            .arg(worktree)
            .args(["status", "--porcelain", "--ignore-submodules=none"])
            .output();
    }
}
