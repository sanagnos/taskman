//! The steps that make a clone, each run by the Cloning worker off the UI thread and reported
//! back, and what undoes them when one fails. The folder's own steps are `folder`'s. Everything
//! runs as a host command for the session (`jail::Host`): a cleared environment, the state folder
//! as its working folder, git by its absolute path.

use super::Record;
use super::refs::{self, Op};
use crate::git::NO_UPKEEP;
use crate::jail::Host;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

/// How long a ref update or a look at one may take.
const GIT_LIMIT: Duration = Duration::from_secs(30);

/// How long building a clone may take: a fetch of the whole repository.
const CLONE_LIMIT: Duration = Duration::from_secs(30 * 60);

/// What Claude Code's sandbox puts in the folder a session works in, over each of these names
/// that isn't there, to keep its commands from writing them: inside the sandbox they show as files
/// git hasn't been told of (on the host they aren't there), which a session's `git add -A` would
/// commit. The clone's own exclude file leaves out those the checkout didn't make, so new files in
/// a `.claude` or `.vscode` the repository has show as they should. It's written once: one the
/// branch gains later (a rebase onto a main that has it) stays excluded, new files in it unseen.
const SANDBOX_MOUNTS: [&str; 12] = [
    "/.bash_profile",
    "/.bashrc",
    "/.claude/",
    "/.gitconfig",
    "/.gitmodules",
    "/.idea",
    "/.mcp.json",
    "/.profile",
    "/.ripgreprc",
    "/.vscode",
    "/.zprofile",
    "/.zshrc",
];

/// Why a clone isn't made of a shallow repository, nor its branch fetched into one: a clone of
/// it would lack the commits it lacks, and what's fetched can't be checked whole there.
pub(super) const SHALLOW_PROJECT: &str = "your repository is shallow (.git/shallow), so a clone \
    can't be made of it or brought back whole: fetch its whole history with git fetch \
    --unshallow";

/// Err when the repository whose common folder is `common` is shallow: it has commits whose
/// parents it lacks, which a clone of it would need and the check of what's fetched can't see
/// past. Checked before a clone's branch or folder is made, as its repository is made, and at
/// each fetch.
pub fn not_shallow(common: &Path) -> Result<(), String> {
    if common.join("shallow").exists() { Err(SHALLOW_PROJECT.into()) } else { Ok(()) }
}

/// git in the user's repository at `repo`, as a host command, for every ref taskman reads or
/// changes there for a clone: none of the repository's hooks, no configuration of the user's or
/// the system's (where a trace target would open a file or socket git hands its children), no
/// lazy fetch, and its git folders named outright, resolved and apart from every clone
/// (`git::project_folders`), so git finds no repository of its own.
pub(super) fn user_git(host: &Host, repo: &Path) -> Result<Command, String> {
    let folders = crate::git::project_folders(repo).map_err(|e| e.to_string())?;
    let mut cmd = host.own_git();
    // A test's stand-in for git on the user's repository alone, the jail's left as it is.
    #[cfg(test)]
    if let Some(stub) = tests::USER_GIT.with(|g| g.borrow().clone()) {
        cmd = host.command(&stub);
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    }
    cmd.arg("-C").arg(repo).args(["-c", "core.hooksPath=/dev/null"]);
    cmd.env("GIT_DIR", &folders.git_dir).env("GIT_COMMON_DIR", &folders.common);
    // An object it doesn't have is never fetched from a promisor remote (`fetch::lazy_fetch_off`).
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    Ok(cmd)
}

pub(super) fn ran(
    cmd: &mut Command,
    input: Option<String>,
    limit: Duration,
) -> Result<Output, String> {
    let out = match input {
        Some(i) => crate::proc::run_with_input(cmd, i.into_bytes(), limit),
        None => crate::proc::run(cmd, limit),
    };
    out.map_err(|e| format!("could not run git: {e}"))
}

pub(super) fn said(o: &Output) -> String {
    crate::untrusted::line(String::from_utf8_lossy(&o.stderr).trim()).to_string()
}

/// Makes the record's branch at its `start`, with its `set` ref beside it, in one transaction:
/// both or neither. With `track` (it starts from origin's, `worktree::Starting::track`), it tracks
/// origin's, as a worktree's would, though `branch.autoSetupRebase` isn't read: it's the user's
/// own configuration, which no git here reads (`user_git`). A branch that's there already is the
/// user's, used as it is, unless its `set` ref says this record made it on an earlier try, which
/// is set to track then if it doesn't (that try stopped before). The commit the clone starts at,
/// which the caller saves as `start`.
pub fn branch(host: &Host, repo: &Path, record: &Record, track: bool) -> Result<String, String> {
    let start = record.start.as_deref().ok_or("the clone's starting commit wasn't saved")?;
    let b = &record.branch;
    let heads = format!("refs/heads/{b}");
    let set = record.reference("set");
    let made = refs::change(
        host,
        repo,
        &[Op::Create { name: &heads, new: start }, Op::Create { name: &set, new: start }],
        refs::by(GIT_LIMIT),
    );
    // Written only for a branch this record made: never over the configuration of one that was
    // there.
    let tracked = |tip: String| {
        if !track {
            return Ok(tip);
        }
        let Err(why) = track_origin(host, repo, b) else { return Ok(tip) };
        Err(match undo_branch(host, repo, record) {
            Ok(None) => why,
            Ok(Some(kept)) | Err(kept) => format!("{why}; {kept}"),
        })
    };
    let made = match made {
        Ok(()) => return tracked(start.to_string()),
        Err(why) => why,
    };
    // Either symbolic refuses here, as it did the transaction.
    let found =
        refs::read(host, repo, &[&heads, &set], refs::by(GIT_LIMIT)).map_err(String::from)?;
    match (found[0].clone(), found[1].clone()) {
        // This record's from an earlier try.
        (Some(tip), Some(_)) => tracked(tip),
        // The ticket's own, which taskman made for its worktree: its `set` ref at the tip found,
        // so its imports move it as they would a branch this record made, and a `before` ref that
        // stays there, as the branch may have commits that are nowhere else and the session can
        // move it off them (`fetch::dropped`). Taken as it is when they can't be written: its
        // imports then wait at the `import` ref.
        (Some(tip), None) if record.adopted => {
            let before = record.reference("before");
            let adopt =
                [Op::Create { name: &set, new: &tip }, Op::Create { name: &before, new: &tip }];
            let _ = refs::change(host, repo, &adopt, refs::by(GIT_LIMIT));
            Ok(tip)
        }
        // The user's branch: as it is now.
        (Some(tip), None) => Ok(tip),
        (None, Some(_)) => Err(format!(
            "{} was made for this ticket and then deleted; taskman doesn't make it again. Its \
             start is at {set}",
            record.branch
        )),
        (None, None) => Err(format!("couldn't make the branch {}: {made}", record.branch)),
    }
}

/// Has the branch `b` track origin's, unless it does already.
fn track_origin(host: &Host, repo: &Path, b: &str) -> Result<(), String> {
    let merge = format!("refs/heads/{b}");
    for (key, value) in [("remote", "origin"), ("merge", merge.as_str())] {
        let key = format!("branch.{b}.{key}");
        let mut cmd = user_git(host, repo)?;
        cmd.args(["config", "--get", &key]);
        let o = ran(&mut cmd, None, GIT_LIMIT)?;
        if o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == value {
            continue;
        }
        let mut cmd = user_git(host, repo)?;
        cmd.args(["config", &key, value]);
        let o = ran(&mut cmd, None, GIT_LIMIT)?;
        if !o.status.success() {
            return Err(format!("couldn't set where {b} pulls from: {}", said(&o)));
        }
    }
    Ok(())
}

/// The branch origin's `HEAD` names now, as `refs/heads/<name>`'s name: Ok(None) when the
/// repository has no origin, Err when it has one whose `HEAD` can't be read, or when git can't
/// tell whether it has one (a configuration it can't read).
pub(super) fn origin_default(
    host: &Host,
    repo: &Path,
    limit: Duration,
) -> Result<Option<String>, String> {
    let until = std::time::Instant::now() + limit;
    let left = || until.saturating_duration_since(std::time::Instant::now());
    let mut cmd = user_git(host, repo)?;
    cmd.args(["remote", "get-url", "origin"]);
    let o = ran(&mut cmd, None, left())?;
    match o.status.code() {
        Some(0) => {}
        _ if no_such_remote(o.status.code(), &String::from_utf8_lossy(&o.stderr)) => {
            return Ok(None);
        }
        _ => {
            return Err(format!(
                "taskman couldn't tell whether the repository has an origin ({})",
                said(&o)
            ));
        }
    }
    let mut cmd = user_git(host, repo)?;
    cmd.args(["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]);
    let o = ran(&mut cmd, None, left())?;
    let named = String::from_utf8_lossy(&o.stdout).trim().to_string();
    match named.strip_prefix("refs/remotes/origin/") {
        Some(b) if o.status.success() && !b.is_empty() => Ok(Some(b.to_string())),
        _ => Err("taskman couldn't tell origin's default branch, which it may be; git remote \
                  set-head origin --auto lets it tell"
            .into()),
    }
}

/// Whether `git remote get-url origin`'s answer says origin isn't there: code 2 from git 2.30,
/// and before that code 128 with a line that is exactly its message (in English: `LC_ALL=C`,
/// `Host::env`), never a word a path could hold.
fn no_such_remote(code: Option<i32>, stderr: &str) -> bool {
    match code {
        Some(2) => true,
        Some(128) => stderr.lines().any(|l| l.trim_end() == "fatal: No such remote 'origin'"),
        _ => false,
    }
}

/// Deletes the record's branch and its `set` ref together, in one transaction, then the
/// branch's configuration (as `git branch -D` does), only when the `set` ref is there (this record
/// made the branch), both are still at `start`, neither is symbolic, it isn't the default branch,
/// as saved or as origin's `HEAD` says now (one that can't be read counts as it), and no checkout
/// uses it (`checked_out`). No commit is lost with it: `start` came from a ref that's still there.
/// Some when it's kept, saying why: a branch that's moved holds someone's work. A branch deleted
/// already keeps its `set` ref, which says this record made it and it was deleted, so a later try
/// doesn't make it again (`branch`). Checked as close to the deletion as can be; git has no such
/// check inside a ref transaction. An adopted branch (`Record::adopted`) is never deleted, and
/// that's not said: it was the ticket's before the record, and stays the ticket's.
pub fn undo_branch(host: &Host, repo: &Path, record: &Record) -> Result<Option<String>, String> {
    let Some(start) = record.start.as_deref() else { return Ok(None) };
    let b = &record.branch;
    if record.adopted {
        return Ok(None);
    }
    let heads = format!("refs/heads/{b}");
    let set = record.reference("set");
    let kept = |why: &str| Ok(Some(format!("the branch {b} is kept: {why}")));
    // A symbolic one is kept as it is; one that can't be read is tried again.
    let (tip, made) = match refs::read(host, repo, &[&heads, &set], refs::by(GIT_LIMIT)) {
        Ok(found) => (found[0].clone(), found[1].clone()),
        Err(refs::Unread::Symbolic(why)) => return kept(&why),
        Err(refs::Unread::Failed(why)) => return Err(why),
    };
    if made.as_deref() != Some(start) {
        return Ok(None);
    }
    // Gone already (the user deleted it): its `set` ref stays, as the deletion's evidence.
    let Some(tip) = tip else { return Ok(None) };
    if *b == record.default {
        return kept("it's the default branch");
    }
    match origin_default(host, repo, GIT_LIMIT) {
        Ok(Some(now)) if now == *b => return kept("it's origin's default branch"),
        Ok(_) => {}
        Err(why) => return kept(&why),
    }
    if tip != start {
        return kept("it has moved since taskman made it");
    }
    if let Some(why) = checked_out(repo, b) {
        return kept(&why);
    }
    let gone = [Op::Delete { name: &heads, old: start }, Op::Delete { name: &set, old: start }];
    refs::change(host, repo, &gone, refs::by(GIT_LIMIT))
        .map_err(|e| format!("couldn't delete the branch {b}: {e}"))?;
    // Its configuration only once it's gone: a deletion that fails keeps where it pulls from and
    // the user's options. None there is fine; one left by a removal cut short is the user's to
    // see in their configuration, and a later branch of that name is made by taskman only with a
    // fresh record, whose `branch` sets where it pulls from.
    let mut cmd = user_git(host, repo)?;
    cmd.args(["config", "--remove-section", &format!("branch.{b}")]);
    let _ = ran(&mut cmd, None, GIT_LIMIT);
    Ok(None)
}

/// How much of a checkout's state file `checked_out` reads: a ref's name, with room to spare.
const STATE_CAP: u64 = 4096;

/// Why a checkout of the repository at `repo` uses `branch`, if one does: the main checkout's or
/// a worktree's `HEAD` names it, or it's being rebased or bisected there. Read from the common
/// folder alone, so a worktree whose folder is on a drive that isn't mounted counts too, and
/// anything that can't be read in time counts as using it, as does a reftable's `HEAD`, which
/// says nothing here. Each file is opened without following a link, and only its start is read.
pub fn checked_out(repo: &Path, branch: &str) -> Option<String> {
    checked_out_by(repo, branch, GIT_LIMIT)
}

/// `checked_out`, given up on after `limit`, which counts as a checkout using it.
pub(super) fn checked_out_by(repo: &Path, branch: &str, limit: Duration) -> Option<String> {
    let (repo, branch) = (repo.to_path_buf(), branch.to_string());
    let (tx, rx) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new().name("taskman-checkouts".into()).spawn(move || {
        let _ = tx.send(checked_out_now(&repo, &branch));
    });
    if let Err(e) = started {
        return Some(format!("couldn't tell whether a checkout uses it ({e})"));
    }
    rx.recv_timeout(limit).unwrap_or_else(|_| {
        Some(
            "taskman couldn't tell in time whether a checkout uses it; is the repository's drive \
             responding?"
                .into(),
        )
    })
}

fn checked_out_now(repo: &Path, branch: &str) -> Option<String> {
    use std::os::fd::OwnedFd;
    let unreadable = |what: &Path, e: &std::io::Error| {
        Some(format!(
            "couldn't tell whether a checkout uses it ({}: {e})",
            crate::untrusted::path(what)
        ))
    };
    // Resolved: the project's `.git` may be a link of the user's (`.git -> ../acme.git`). Only
    // what's inside it is opened without following one.
    let common = match crate::git::common_folder(repo).and_then(std::fs::canonicalize) {
        Ok(c) => c,
        Err(e) => return unreadable(repo, &e),
    };
    let top = match super::open_dir(None, common.as_os_str()) {
        Ok(fd) => fd,
        Err(e) => return unreadable(&common, &e),
    };
    let Ok(main) = top.try_clone() else {
        return Some("couldn't tell whether a checkout uses it".into());
    };
    let mut checkouts: Vec<(OwnedFd, String)> = vec![(main, "the main checkout".to_string())];
    let worktrees = common.join("worktrees");
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    match crate::jail::open_at(Some(&top), std::ffi::OsStr::new("worktrees"), flags) {
        Ok(list) => {
            let read = std::fs::read_dir(format!("/proc/self/fd/{}", list.as_raw_fd()));
            let entries = match read {
                Ok(entries) => entries,
                Err(e) => return unreadable(&worktrees, &e),
            };
            for entry in entries {
                let name = match entry {
                    Ok(e) => e.file_name(),
                    Err(e) => return unreadable(&worktrees, &e),
                };
                let dir = match super::open_dir(Some(&list), &name) {
                    Ok(dir) => dir,
                    // Not a worktree's folder, which git passes over too.
                    Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
                        continue;
                    }
                    Err(e) => return unreadable(&worktrees.join(&name), &e),
                };
                // Its folder, as git keeps it: `<folder>/.git`.
                let shown = match read_capped(&dir, "gitdir") {
                    Ok(Some(gitdir)) => {
                        let gitdir = gitdir.trim();
                        let folder = gitdir.strip_suffix("/.git").unwrap_or(gitdir);
                        format!(
                            "the worktree at {} (if that's gone, `git worktree prune` forgets it)",
                            crate::untrusted::path(Path::new(folder))
                        )
                    }
                    _ => format!("the worktree {}", crate::untrusted::path(Path::new(&name))),
                };
                checkouts.push((dir, shown));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return unreadable(&worktrees, &e),
    }
    let full = format!("refs/heads/{branch}");
    let states = [
        ("HEAD", "checked out"),
        ("rebase-merge/head-name", "being rebased"),
        ("rebase-apply/head-name", "being rebased"),
        ("BISECT_START", "being bisected"),
    ];
    for (dir, checkout) in &checkouts {
        for (file, doing) in states {
            let text = match read_capped(dir, file) {
                Ok(Some(t)) => t,
                Ok(None) => continue,
                Err(e) => return Some(format!("couldn't tell whether {checkout} uses it ({e})")),
            };
            let named = text.trim();
            let named = named.strip_prefix("ref:").map(str::trim).unwrap_or(named);
            if named == full || file == "BISECT_START" && named == branch {
                return Some(format!("it's {doing} in {checkout}"));
            }
            if file == "HEAD" && named == "refs/heads/.invalid" {
                return Some(
                    "the repository keeps its refs in a reftable, where taskman can't tell which \
                     checkouts use it"
                        .into(),
                );
            }
        }
    }
    None
}

/// The start of the file `rel` (a name, or a folder's and a name) in the open folder `dir`, read
/// without following a link and up to `STATE_CAP`: None when it isn't there, Err for anything
/// but a file.
fn read_capped(dir: &std::os::fd::OwnedFd, rel: &str) -> std::io::Result<Option<String>> {
    use std::io::Read;
    let gone = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(e),
    };
    let (folder, name) = match rel.split_once('/') {
        Some((folder, name)) => match super::open_dir(Some(dir), std::ffi::OsStr::new(folder)) {
            Ok(fd) => (Some(fd), name),
            Err(e) => return gone(e),
        },
        None => (None, rel),
    };
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let at = folder.as_ref().unwrap_or(dir);
    let file = match crate::jail::open_at(Some(at), std::ffi::OsStr::new(name), flags) {
        Ok(fd) => std::fs::File::from(fd),
        Err(e) => return gone(e),
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other(format!("{rel} isn't a file")));
    }
    let mut text = Vec::new();
    file.take(STATE_CAP).read_to_end(&mut text)?;
    Ok(Some(String::from_utf8_lossy(&text).into_owned()))
}

/// Whether git's message says its check of each object refused one (`transfer.fsckObjects`), as
/// it says it with `LC_ALL=C`: never by a word a path could hold.
fn fsck_refused(said: &str) -> bool {
    said.contains("fsck error") || said.contains("error in object")
}

/// Where a push from a clone goes: nowhere. A path, not a `name::` URL, which would have git look
/// for a `git-remote-<name>` helper on the session's PATH.
pub const NO_PUSH: &str = "/sandboxed-sessions-cannot-push/push-from-your-own-checkout";

/// Builds the clone in the folder `folder::make` made, as `git clone` would but in place: `init`
/// into the prepared `.git`, origin set to the user's repository (its branches as `origin/*`, and
/// its copy of its remote's as `upstream/*`, which the session updates with `git fetch origin`),
/// the fetch, and the record's branch checked out at its `start`, tracking origin's. With no
/// configuration of the user's or the system's, none of the repository's hooks or filters, every
/// object checked as it comes, and no git left running in the clone after it (`NO_UPKEEP`). It's
/// the only git that ever runs there on the host, before any session has. Some when the branch
/// moved in the user's repository meanwhile: the clone starts at `start` all the same, where its
/// work is followed from.
pub fn repository(host: &Host, repo: &Path, record: &Record) -> Result<Option<String>, String> {
    let start = record.start.as_deref().ok_or("the clone's starting commit wasn't saved")?;
    let _working = super::folder::working(record, "making the repository in")?;
    let clone = &record.real;
    // The clone's git folder, as `folder::make` made it, named outright as the user's are.
    let clone_git = clone.join(".git");
    let git = || {
        let mut cmd = host.own_git();
        cmd.env("GIT_DIR", &clone_git).env("GIT_COMMON_DIR", &clone_git);
        // Its messages in English, which `fsck_refused` reads.
        cmd.env("LC_ALL", "C");
        cmd.args(["-c", "core.hooksPath=/dev/null", "-c", "transfer.fsckObjects=true"]);
        cmd.args(["-c", "fetch.recurseSubmodules=false", "-c", "submodule.recurse=false"]);
        cmd.args(NO_UPKEEP);
        cmd.arg("-C").arg(clone);
        cmd
    };
    let run = |cmd: &mut Command, limit: Duration, what: &str| -> Result<(), String> {
        match crate::proc::run(cmd, limit) {
            Ok(o) if o.status.success() => Ok(()),
            // Every object is checked as it comes, the user's own too.
            Ok(o) if fsck_refused(&said(&o)) => Err(format!(
                "{what} failed: git's check of each object (transfer.fsckObjects) refused one in \
                 your repository: {}",
                said(&o)
            )),
            Ok(o) => Err(format!("{what} failed: {}", said(&o))),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                Err(format!("{what} took over {} minutes", limit.as_secs().div_ceil(60)))
            }
            Err(e) => Err(format!("could not run git: {e}")),
        }
    };
    // The fetch runs git-upload-pack on the host in the user's repository: given its common
    // folder as resolved and checked, never a clone's, and `--strict`, so it takes that folder as
    // it is rather than trying `<folder>/.git` and the like first. The common folder, not a linked
    // worktree's record: it holds every branch, and outlives the worktree.
    let folders = crate::git::project_folders(repo).map_err(|e| e.to_string())?;
    crate::sandbox::layout::not_apart(host, repo, &folders)?;
    not_shallow(&folders.common)?;
    let fetch = || {
        let mut cmd = git();
        cmd.args(["-c", "remote.origin.uploadpack=git-upload-pack --strict"]);
        cmd.args(["fetch", "-q", "--no-recurse-submodules", "origin"]);
        cmd
    };
    run(git().args(["init", "-q", "--template="]), GIT_LIMIT, "git init")?;
    run(git().args(["remote", "add", "origin"]).arg(&folders.common), GIT_LIMIT, "git remote")?;
    let upstream = "+refs/remotes/origin/*:refs/remotes/upstream/*";
    run(git().args(["config", "--add", "remote.origin.fetch", upstream]), GIT_LIMIT, "git config")?;
    // origin is the user's git folder, which the sandbox doesn't show, so a push from the clone
    // fails anyway: this says why in git's own message. Read by the session's git only.
    run(git().args(["config", "remote.origin.pushurl", NO_PUSH]), GIT_LIMIT, "git config")?;
    let fetching = "fetching the repository into the clone";
    run(&mut fetch(), CLONE_LIMIT, fetching)?;
    let found = |rev: &str| -> Result<Option<String>, String> {
        let mut cmd = git();
        cmd.args(["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]);
        let o = ran(&mut cmd, None, GIT_LIMIT)?;
        Ok(o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()))
    };
    // A branch reset away from `start` meanwhile brings it no more: its `set` ref still holds it.
    if found(start)?.is_none() {
        // Again: the first fetch may have taken long enough for `.git` to be pointed elsewhere.
        if crate::git::project_folders(repo).map_err(|e| e.to_string())? != folders {
            return Err("your repository's .git changed while its clone was made; try again once \
                        it's settled"
                .into());
        }
        run(fetch().arg(record.reference("set")), CLONE_LIMIT, fetching)?;
    }
    let b = &record.branch;
    run(
        git().args(["checkout", "-q", "--no-recurse-submodules", "-b", b, start]),
        CLONE_LIMIT,
        "checking out the clone",
    )?;
    // Before any session has run there, so the folder is still only taskman's.
    let info = clone_git.join("info");
    let absent = |m: &&str| {
        let name = m.trim_matches('/');
        std::fs::symlink_metadata(record.path.join(name)).is_err()
    };
    let exclude: String =
        SANDBOX_MOUNTS.into_iter().filter(absent).map(|m| format!("{m}\n")).collect();
    std::fs::create_dir_all(&info)
        .and_then(|()| std::fs::write(info.join("exclude"), exclude))
        .map_err(|e| format!("couldn't write the clone's .git/info/exclude: {e}"))?;
    let tracked = format!("refs/remotes/origin/{b}");
    let origin = found(&tracked)?;
    if origin.is_some() {
        let upstream = format!("--set-upstream-to=origin/{b}");
        run(git().args(["branch", "-q", &upstream, b]), GIT_LIMIT, "git branch")?;
    }
    Ok((origin.as_deref() != Some(start)).then(|| {
        let short = &start[..start.len().min(12)];
        format!(
            "{b} moved in your repository while its clone was made; the clone starts at {short}, \
             where taskman made it"
        )
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::clone::folder::{self, Gone};
    use crate::clone::{At, Stage};
    use std::path::PathBuf;

    thread_local! {
        /// A program `user_git` runs on this thread instead of the host's git.
        pub(crate) static USER_GIT: std::cell::RefCell<Option<PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }

    /// A host for git alone: this machine's git, the test's state folder.
    pub(crate) fn host() -> Host {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let git = crate::sandbox::resolve("git", &path).expect("git");
        let programs = crate::jail::Programs { git, bwrap: "/bin/sh".into() };
        Host { programs, state: crate::store::state_dir(), home: "/home/tester".into() }
    }

    pub(crate) fn git(host: &Host, dir: &Path, args: &[&str]) -> String {
        let mut cmd = host.own_git();
        // No git left running after it, which a test's deletion of its folder would race.
        cmd.args(NO_UPKEEP).arg("-C").arg(dir).args(args);
        cmd.env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@e");
        cmd.env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@e");
        let o = crate::proc::run(&mut cmd, Duration::from_secs(20)).unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A user's repository at `name` with a commit on main, and a Cloning record for a clone of
    /// it beside it on `eng-52`, starting at main's commit.
    pub(crate) fn setup(name: &str) -> (Host, PathBuf, Record) {
        let host = host();
        let root = crate::store::state_dir().join("clone-make").join(name);
        let repo = root.join("acme");
        std::fs::create_dir_all(&repo).unwrap();
        git(&host, &repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README"), "acme").unwrap();
        git(&host, &repo, &["add", "README"]);
        git(&host, &repo, &["commit", "-q", "-m", "first"]);
        let r = record_for(&host, &repo, &root.join("clone"));
        (host, repo, r)
    }

    /// A Cloning record for a clone of `repo` at `clone`, starting where `repo` is checked out.
    fn record_for(host: &Host, repo: &Path, clone: &Path) -> Record {
        let mut r = crate::clone::tests::record(Stage::Cloning);
        r.path = clone.to_path_buf();
        let parent = std::fs::canonicalize(clone.parent().unwrap()).unwrap();
        r.real = parent.join(clone.file_name().unwrap());
        r.identity = None;
        r.owner.repo = repo.to_path_buf();
        r.start = Some(git(host, repo, &["rev-parse", "HEAD"]));
        r
    }

    fn refs(host: &Host, repo: &Path) -> String {
        git(host, repo, &["for-each-ref", "--format=%(refname)"])
    }

    /// A hook at `hook` that leaves `marker` when it runs.
    fn plant(hook: &Path, marker: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A new branch is made with its `set` ref, and undone with it while both are where they
    /// were made; a branch that's moved, or the user's own, stays.
    #[test]
    fn makes_and_undoes_the_branch_with_its_set_ref() {
        let (host, repo, r) = setup("branch");
        let start = r.start.clone().unwrap();
        assert_eq!(branch(&host, &repo, &r, false), Ok(start.clone()));
        assert_eq!(git(&host, &repo, &["rev-parse", "eng-52"]), start);
        assert_eq!(git(&host, &repo, &["rev-parse", &r.reference("set")]), start);
        // Again, as after a crash: the set ref says it's this record's, at its tip.
        assert_eq!(branch(&host, &repo, &r, false), Ok(start.clone()));
        assert_eq!(undo_branch(&host, &repo, &r), Ok(None));
        assert_eq!(refs(&host, &repo), "refs/heads/main");
        // The user's own branch is used at its tip, and never undone.
        git(&host, &repo, &["commit", "-q", "--allow-empty", "-m", "second"]);
        git(&host, &repo, &["branch", "eng-52", "main"]);
        let tip = git(&host, &repo, &["rev-parse", "main"]);
        assert_eq!(branch(&host, &repo, &r, false), Ok(tip.clone()));
        let theirs = Record { start: Some(tip.clone()), ..r.clone() };
        assert_eq!(undo_branch(&host, &repo, &theirs), Ok(None));
        assert_eq!(git(&host, &repo, &["rev-parse", "eng-52"]), tip);
    }

    /// An adopted branch, the ticket's own from its worktree, is taken at its tip with the
    /// record's `set` ref put there, so imports move it, and it's never deleted, though `set` and
    /// the branch are where they were put.
    #[test]
    fn adopts_the_tickets_branch_and_never_deletes_it() {
        let (host, repo, r) = setup("adopt");
        git(&host, &repo, &["branch", "eng-52", "main"]);
        git(&host, &repo, &["commit", "-q", "--allow-empty", "-m", "past"]);
        let tip = git(&host, &repo, &["rev-parse", "eng-52"]);
        let r =
            Record { adopted: true, start: Some(git(&host, &repo, &["rev-parse", "HEAD"])), ..r };
        assert_eq!(branch(&host, &repo, &r, false), Ok(tip.clone()));
        assert_eq!(git(&host, &repo, &["rev-parse", &r.reference("set")]), tip);
        assert_eq!(git(&host, &repo, &["rev-parse", &r.reference("before")]), tip);
        let r = Record { start: Some(tip.clone()), ..r };
        assert_eq!(branch(&host, &repo, &r, false), Ok(tip.clone()), "again, as after a crash");
        assert_eq!(undo_branch(&host, &repo, &r), Ok(None));
        assert_eq!(git(&host, &repo, &["rev-parse", "eng-52"]), tip);
        // Not adopted, the same record would have taken it as the user's, as it was.
        let theirs = Record { adopted: false, ..r.clone() };
        git(&host, &repo, &["update-ref", "-d", &r.reference("set")]);
        assert_eq!(branch(&host, &repo, &theirs, false), Ok(tip));
        assert!(!refs(&host, &repo).contains(&r.reference("set")));
    }

    /// A branch this record made that has moved since keeps its work: it isn't undone, and that's
    /// said. One deleted after it was made isn't made again.
    #[test]
    fn leaves_a_moved_branch_and_doesnt_remake_a_deleted_one() {
        let (host, repo, r) = setup("moved");
        branch(&host, &repo, &r, false).unwrap();
        git(&host, &repo, &["checkout", "-q", "eng-52"]);
        git(&host, &repo, &["commit", "-q", "--allow-empty", "-m", "work"]);
        git(&host, &repo, &["checkout", "-q", "main"]);
        let kept = undo_branch(&host, &repo, &r).unwrap().unwrap();
        assert!(kept.contains("moved"), "{kept}");
        assert!(git(&host, &repo, &["branch", "--list", "eng-52"]).contains("eng-52"));
        git(&host, &repo, &["branch", "-D", "-q", "eng-52"]);
        assert!(branch(&host, &repo, &r, false).unwrap_err().contains("deleted"));
    }

    /// A branch a checkout uses (checked out in the main checkout or a worktree, being rebased
    /// or bisected) or the default branch is never undone, though it's where it was made; once
    /// nothing uses it, it is.
    #[test]
    fn leaves_a_branch_a_checkout_uses() {
        let (host, repo, r) = setup("used");
        branch(&host, &repo, &r, false).unwrap();
        let undo = || undo_branch(&host, &repo, &r).unwrap();
        let both = |host: &Host| {
            let refs = refs(host, &repo);
            assert!(refs.contains("refs/heads/eng-52") && refs.contains(&r.reference("set")));
        };
        git(&host, &repo, &["checkout", "-q", "eng-52"]);
        assert!(undo().unwrap().contains("checked out in the main checkout"));
        both(&host);
        git(&host, &repo, &["checkout", "-q", "main"]);
        let wt = repo.parent().unwrap().join("wt");
        git(&host, &repo, &["worktree", "add", "-q", &wt.to_string_lossy(), "eng-52"]);
        let why = undo().unwrap();
        let at = format!("the worktree at {}", wt.display());
        assert!(why.contains(&at) && why.contains("git worktree prune"), "{why}");
        both(&host);
        git(&host, &repo, &["worktree", "remove", &wt.to_string_lossy()]);
        let state = repo.join(".git/rebase-merge");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("head-name"), "refs/heads/eng-52\n").unwrap();
        assert!(undo().unwrap().contains("being rebased"));
        std::fs::remove_dir_all(&state).unwrap();
        std::fs::write(repo.join(".git/BISECT_START"), "eng-52\n").unwrap();
        assert!(undo().unwrap().contains("being bisected"));
        std::fs::remove_file(repo.join(".git/BISECT_START")).unwrap();
        // A HEAD that can't be read counts as using it: not a file, or a link, which isn't
        // followed.
        let head = repo.join(".git/worktrees/gone");
        std::fs::create_dir_all(head.join("HEAD")).unwrap();
        assert!(undo().unwrap().contains("couldn't tell"));
        std::fs::remove_dir_all(head.join("HEAD")).unwrap();
        let elsewhere = repo.parent().unwrap().join("elsewhere");
        std::fs::write(&elsewhere, "ref: refs/heads/main\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, head.join("HEAD")).unwrap();
        assert!(undo().unwrap().contains("couldn't tell"));
        std::fs::remove_dir_all(&head).unwrap();
        // Only its start is read.
        let long =
            format!("ref: refs/heads/eng-52{}", " ".repeat(usize::try_from(STATE_CAP).unwrap()));
        std::fs::write(repo.join(".git/BISECT_START"), format!("{}x", &long[5..])).unwrap();
        assert!(undo().unwrap().contains("being bisected"));
        std::fs::remove_file(repo.join(".git/BISECT_START")).unwrap();
        let default = Record { default: "eng-52".into(), ..r.clone() };
        assert!(undo_branch(&host, &repo, &default).unwrap().unwrap().contains("default branch"));
        both(&host);
        assert_eq!(undo(), None);
        assert_eq!(refs(&host, &repo), "refs/heads/main");
    }

    /// The default branch as origin's `HEAD` says now is kept too, and so is any while origin has
    /// one that can't be read; with no origin, the saved one alone counts.
    #[test]
    fn the_default_branch_now_is_never_undone() {
        let (host, repo, r) = setup("default-now");
        branch(&host, &repo, &r, false).unwrap();
        let undo = || undo_branch(&host, &repo, &r).unwrap();
        // A configuration git can't read for the remote: whether there's an origin is unknown.
        let config = repo.join(".git/config");
        let before = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, format!("{before}[remote \"origin\"]\n\turl\n")).unwrap();
        assert!(undo().unwrap().contains("whether the repository has an origin"));
        std::fs::write(&config, before).unwrap();
        git(&host, &repo, &["remote", "add", "origin", &repo.to_string_lossy()]);
        let why = undo().unwrap();
        assert!(why.contains("couldn't tell origin's default branch"), "{why}");
        assert!(why.contains("git remote set-head origin --auto"), "{why}");
        git(&host, &repo, &["update-ref", "refs/remotes/origin/eng-52", "main"]);
        git(
            &host,
            &repo,
            &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/eng-52"],
        );
        assert!(undo().unwrap().contains("origin's default branch"));
        git(&host, &repo, &["update-ref", "refs/remotes/origin/main", "main"]);
        git(
            &host,
            &repo,
            &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"],
        );
        assert_eq!(undo(), None);
        assert!(!refs(&host, &repo).contains("refs/heads/eng-52"));
    }

    /// A repository whose `.git` is a link of the user's (`.git -> ../acme.git`) is read through
    /// it: what's checked out there is told, and a branch nothing uses is undone.
    #[test]
    fn a_git_folder_through_a_link_is_read() {
        let (host, repo, r) = setup("linked");
        let real = repo.parent().unwrap().join("acme.git");
        std::fs::rename(repo.join(".git"), &real).unwrap();
        std::os::unix::fs::symlink(&real, repo.join(".git")).unwrap();
        branch(&host, &repo, &r, false).unwrap();
        git(&host, &repo, &["checkout", "-q", "eng-52"]);
        let why = undo_branch(&host, &repo, &r).unwrap().unwrap_or_default();
        assert!(why.contains("checked out in the main checkout"), "{why}");
        git(&host, &repo, &["checkout", "-q", "main"]);
        assert_eq!(undo_branch(&host, &repo, &r), Ok(None));
        assert_eq!(refs(&host, &repo), "refs/heads/main");
    }

    /// A branch the user deleted keeps its `set` ref, whatever the default branch is or whether
    /// it can be told: it says this record made the branch and it was deleted, so a later try
    /// doesn't make it again.
    #[test]
    fn a_deleted_branch_keeps_its_set_ref_and_isnt_made_again() {
        let (host, repo, r) = setup("deleted");
        branch(&host, &repo, &r, false).unwrap();
        git(&host, &repo, &["branch", "-q", "-D", "eng-52"]);
        git(&host, &repo, &["remote", "add", "origin", &repo.to_string_lossy()]);
        let default = Record { default: "eng-52".into(), ..r.clone() };
        assert_eq!(undo_branch(&host, &repo, &default), Ok(None));
        let set = r.reference("set");
        assert_eq!(refs(&host, &repo), format!("refs/heads/main\n{set}"));
        // A retry, as after a restart.
        let why = branch(&host, &repo, &r, false).unwrap_err();
        assert!(why.contains("was made for this ticket and then deleted"), "{why}");
        assert_eq!(refs(&host, &repo), format!("refs/heads/main\n{set}"));
    }

    /// A branch made from origin's tracks it, as a worktree's does; its configuration goes when
    /// it's undone.
    #[test]
    fn a_branch_from_origin_tracks_it() {
        let (host, repo, r) = setup("track");
        branch(&host, &repo, &r, true).unwrap();
        assert_eq!(git(&host, &repo, &["config", "branch.eng-52.remote"]), "origin");
        assert_eq!(git(&host, &repo, &["config", "branch.eng-52.merge"]), "refs/heads/eng-52");
        assert_eq!(undo_branch(&host, &repo, &r), Ok(None));
        let left = git(&host, &repo, &["config", "--list", "--local"]);
        assert!(!left.contains("branch.eng-52"), "{left}");
        // A try that stopped before its tracking was written: the next writes it.
        branch(&host, &repo, &r, false).unwrap();
        assert_eq!(branch(&host, &repo, &r, true), Ok(r.start.clone().unwrap()));
        assert_eq!(git(&host, &repo, &["config", "branch.eng-52.merge"]), "refs/heads/eng-52");
        // The user's branch, made without taskman, keeps its configuration as it is.
        let theirs = Record { branch: "theirs".into(), id: "fedcba9876543210".into(), ..r };
        git(&host, &repo, &["branch", "-q", "theirs", "main"]);
        branch(&host, &repo, &theirs, true).unwrap();
        let left = git(&host, &repo, &["config", "--list", "--local"]);
        assert!(!left.contains("branch.theirs"), "{left}");
    }

    /// A branch that's an alias of main (a symbolic ref) at the very commit taskman would
    /// expect is never taken for the record's: not made over, not undone (as the retry's
    /// clean-up and a failed attempt's rollback do), and main and the alias stay as they were.
    #[test]
    fn an_alias_of_main_is_never_made_or_undone() {
        let (host, repo, r) = setup("alias");
        let main = git(&host, &repo, &["rev-parse", "main"]);
        let alias = |host: &Host, repo: &Path| {
            assert_eq!(git(host, repo, &["symbolic-ref", "refs/heads/eng-52"]), "refs/heads/main");
            assert_eq!(git(host, repo, &["rev-parse", "main"]), main);
        };
        git(&host, &repo, &["symbolic-ref", "refs/heads/eng-52", "refs/heads/main"]);
        let why = branch(&host, &repo, &r, true).unwrap_err();
        assert!(why.contains("refs/heads/eng-52 is a symbolic ref, to refs/heads/main"), "{why}");
        alias(&host, &repo);
        assert_eq!(refs(&host, &repo), "refs/heads/eng-52\nrefs/heads/main");
        // Made by this record, then turned into an alias at the same commit.
        git(&host, &repo, &["update-ref", "-d", "--no-deref", "refs/heads/eng-52"]);
        branch(&host, &repo, &r, true).unwrap();
        git(&host, &repo, &["update-ref", "-d", "--no-deref", "refs/heads/eng-52"]);
        git(&host, &repo, &["symbolic-ref", "refs/heads/eng-52", "refs/heads/main"]);
        let kept = undo_branch(&host, &repo, &r).unwrap().unwrap();
        assert!(kept.contains("is kept: refs/heads/eng-52 is a symbolic ref"), "{kept}");
        alias(&host, &repo);
        assert_eq!(git(&host, &repo, &["rev-parse", &r.reference("set")]), main);
        assert_eq!(git(&host, &repo, &["config", "branch.eng-52.remote"]), "origin");
    }

    /// A deletion that fails (here a ref lock left by another git) keeps the branch's
    /// configuration, where it pulls from and the user's own options: it goes only with the
    /// branch.
    #[test]
    fn a_branch_kept_by_a_failed_deletion_keeps_its_configuration() {
        let (host, repo, r) = setup("lock");
        branch(&host, &repo, &r, true).unwrap();
        git(&host, &repo, &["config", "branch.eng-52.rebase", "true"]);
        let lock = repo.join(".git/refs/heads/eng-52.lock");
        std::fs::write(&lock, "").unwrap();
        let why = undo_branch(&host, &repo, &r).unwrap_err();
        assert!(why.starts_with("couldn't delete the branch eng-52"), "{why}");
        assert_eq!(git(&host, &repo, &["config", "branch.eng-52.remote"]), "origin");
        assert_eq!(git(&host, &repo, &["config", "branch.eng-52.rebase"]), "true");
        assert_eq!(git(&host, &repo, &["rev-parse", "eng-52"]), r.start.clone().unwrap());
        std::fs::remove_file(&lock).unwrap();
        assert_eq!(undo_branch(&host, &repo, &r), Ok(None));
        let left = git(&host, &repo, &["config", "--list", "--local"]);
        assert!(!left.contains("branch.eng-52"), "{left}");
    }

    /// A shallow repository gets no clone: it lacks commits a clone of it would need.
    #[test]
    fn a_shallow_project_gets_no_clone() {
        let (host, repo, mut r) = setup("shallow-project");
        r.start = Some(git(&host, &repo, &["rev-parse", "HEAD"]));
        branch(&host, &repo, &r, false).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        std::fs::write(repo.join(".git/shallow"), r.start.clone().unwrap() + "\n").unwrap();
        assert_eq!(repository(&host, &repo, &r), Err(SHALLOW_PROJECT.to_string()));
    }

    /// The clone is built in the folder taskman made, on its branch at `start` tracking the
    /// user's, with origin's branches as upstream's.
    #[test]
    fn builds_the_clone_in_place() {
        let (host, repo, mut r) = setup("build");
        std::fs::create_dir_all(repo.join(".vscode")).unwrap();
        std::fs::write(repo.join(".vscode/settings.json"), "{}").unwrap();
        git(&host, &repo, &["add", ".vscode"]);
        git(&host, &repo, &["commit", "-q", "-m", "editor"]);
        r.start = Some(git(&host, &repo, &["rev-parse", "HEAD"]));
        git(&host, &repo, &["update-ref", "refs/remotes/origin/main", "main"]);
        branch(&host, &repo, &r, false).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        assert_eq!(repository(&host, &repo, &r), Ok(None));
        assert_eq!(std::fs::read_to_string(r.path.join("README")).unwrap(), "acme");
        assert_eq!(git(&host, &r.path, &["symbolic-ref", "HEAD"]), "refs/heads/eng-52");
        assert_eq!(
            git(&host, &r.path, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
            "origin/eng-52"
        );
        assert_eq!(
            git(&host, &r.path, &["rev-parse", "refs/remotes/upstream/main"]),
            r.start.clone().unwrap()
        );
        assert!(r.path.join(".git").join(crate::clone::TOKEN_FILE).exists());
        // A push says why it can't, and pushes nothing.
        let mut push = host.own_git();
        push.arg("-C").arg(&r.path).args(["push", "origin", "eng-52"]).env("LC_ALL", "C");
        let o = crate::proc::run(&mut push, Duration::from_secs(20)).unwrap();
        let said = String::from_utf8_lossy(&o.stderr);
        assert!(!o.status.success() && said.contains(NO_PUSH), "{said}");
        assert!(!git(&host, &repo, &["branch", "--list", "eng-52"]).is_empty());
        assert_eq!(git(&host, &repo, &["rev-parse", "eng-52"]), r.start.clone().unwrap());
        // What the sandbox puts in the folder isn't work to commit; the same names deeper are, and
        // so is a new file in a folder the repository has, which the sandbox doesn't cover.
        std::fs::write(r.path.join(".bashrc"), "").unwrap();
        std::fs::create_dir_all(r.path.join(".claude")).unwrap();
        std::fs::write(r.path.join(".claude/settings.json"), "{}").unwrap();
        std::fs::create_dir_all(r.path.join("sub")).unwrap();
        std::fs::write(r.path.join("sub/.bashrc"), "").unwrap();
        std::fs::write(r.path.join(".vscode/launch.json"), "{}").unwrap();
        let untracked = git(&host, &r.path, &["status", "--porcelain", "-uall"]);
        assert_eq!(untracked, "?? .vscode/launch.json\n?? sub/.bashrc");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
    }

    /// A project whose `.git` is a file is cloned when it's a linked worktree, from the
    /// repository's common folder; one whose `.git` names a separate git folder isn't, as its
    /// objects would be left behind, and nothing's fetched into its clone.
    #[test]
    fn a_linked_worktree_is_cloned_and_a_separate_git_folder_refused() {
        let (host, main, _) = setup("git-file");
        let root = main.parent().unwrap().to_path_buf();
        let linked = root.join("linked");
        git(&host, &main, &["worktree", "add", "-q", "-b", "side", &linked.to_string_lossy()]);
        let separate = root.join("separate");
        let elsewhere = root.join("separate.git");
        let (s, e) = (separate.to_string_lossy(), elsewhere.to_string_lossy());
        git(&host, &root, &["init", "-q", "-b", "main", "--separate-git-dir", &e, &s]);
        std::fs::write(separate.join("README"), "acme").unwrap();
        git(&host, &separate, &["add", "README"]);
        git(&host, &separate, &["commit", "-q", "-m", "first"]);
        for repo in [&linked, &separate] {
            let clone = root.join(format!("clone-{}", repo.file_name().unwrap().display()));
            let mut r = record_for(&host, repo, &clone);
            branch(&host, repo, &r, false).unwrap();
            r.identity = Some(folder::make(&r).unwrap());
            let made = repository(&host, repo, &r);
            if repo == &separate {
                let why = made.unwrap_err();
                assert!(why.contains("names a separate git folder"), "{why}");
                assert!(!r.path.join(".git/config").exists(), "the clone was made");
            } else {
                assert_eq!(made, Ok(None));
                assert_eq!(git(&host, &r.path, &["rev-parse", "HEAD"]), r.start.clone().unwrap());
                let origin = git(&host, &r.path, &["remote", "get-url", "origin"]);
                let common = std::fs::canonicalize(main.join(".git")).unwrap();
                assert_eq!(PathBuf::from(origin), common);
            }
            assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
        }
    }

    /// A branch that moves in the user's repository while the clone is made, even reset away
    /// from where it started, doesn't move the clone's start, and that's said.
    #[test]
    fn the_clone_starts_where_its_branch_was_made() {
        let (host, repo, mut r) = setup("start");
        branch(&host, &repo, &r, false).unwrap();
        git(&host, &repo, &["checkout", "-q", "--orphan", "other"]);
        git(&host, &repo, &["commit", "-q", "--allow-empty", "-m", "unrelated"]);
        git(&host, &repo, &["branch", "-f", "eng-52", "other"]);
        git(&host, &repo, &["branch", "-f", "main", "other"]);
        r.identity = Some(folder::make(&r).unwrap());
        let note = repository(&host, &repo, &r).unwrap().unwrap();
        assert!(note.contains("moved"), "{note}");
        assert_eq!(git(&host, &r.path, &["rev-parse", "HEAD"]), r.start.clone().unwrap());
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
    }

    /// No hook of the user's repository runs for the branch, and none in the clone runs for its
    /// making; each planted hook runs for a git without the pin.
    #[test]
    fn runs_no_hooks() {
        let (host, repo, mut r) = setup("hooks");
        let root = repo.parent().unwrap().to_path_buf();
        let user_marker = root.join("user-hook-ran");
        plant(&repo.join(".git/hooks/reference-transaction"), &user_marker);
        git(&host, &repo, &["update-ref", "refs/heads/probe", "main"]);
        assert!(user_marker.exists(), "the planted reference-transaction hook didn't run");
        std::fs::remove_file(&user_marker).unwrap();
        git(
            &host,
            &repo,
            &["-c", "core.hooksPath=/dev/null", "update-ref", "-d", "refs/heads/probe"],
        );
        branch(&host, &repo, &r, true).unwrap();
        assert_eq!(undo_branch(&host, &repo, &r), Ok(None));
        branch(&host, &repo, &r, false).unwrap();
        assert!(!user_marker.exists(), "a hook of the user's repository ran");
        let clone_marker = root.join("clone-hook-ran");
        r.identity = Some(folder::make(&r).unwrap());
        plant(&r.path.join(".git/hooks/post-checkout"), &clone_marker);
        repository(&host, &repo, &r).unwrap();
        assert!(!clone_marker.exists(), "a hook in the clone ran");
        git(&host, &r.path, &["checkout", "-q", "-b", "probe"]);
        assert!(clone_marker.exists(), "the planted post-checkout hook didn't run");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
    }

    /// No git a clone's making runs reads the user's or the system's configuration: a trace
    /// target in the home folder's `.gitconfig` is never opened.
    #[test]
    fn reads_no_configuration_of_the_users() {
        let (mut host, repo, mut r) = setup("config");
        let home = repo.parent().unwrap().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let trace = home.join("trace.json");
        let config = format!("[trace2]\n\teventTarget = {}\n", trace.display());
        std::fs::write(home.join(".gitconfig"), config).unwrap();
        host.home = home;
        // The planted target works for a git that reads it.
        let mut plain = host.command(Path::new("git"));
        plain.arg("-C").arg(&repo).arg("status");
        crate::proc::run(&mut plain, Duration::from_secs(10)).unwrap();
        assert!(trace.exists(), "the planted trace target wasn't used");
        std::fs::remove_file(&trace).unwrap();
        git(&host, &repo, &["update-ref", "refs/remotes/origin/main", "main"]);
        branch(&host, &repo, &r, true).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        repository(&host, &repo, &r).unwrap();
        undo_branch(&host, &repo, &r).unwrap();
        assert!(!trace.exists(), "a git read the user's configuration");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
    }

    /// No git a clone's making runs starts automatic gc or maintenance, which git 2.47 and later
    /// leave running in the clone after the command has ended: a git tracing each command it runs
    /// shows none.
    #[test]
    fn leaves_no_git_running_in_the_clone() {
        use std::os::unix::fs::PermissionsExt;
        let (mut host, repo, mut r) = setup("upkeep");
        let root = repo.parent().unwrap().to_path_buf();
        let trace = root.join("trace");
        let traced = root.join("traced/git");
        std::fs::create_dir_all(traced.parent().unwrap()).unwrap();
        let (to, real) = (trace.display(), host.programs.git.display());
        std::fs::write(&traced, format!("#!/bin/sh\nGIT_TRACE='{to}' exec '{real}' \"$@\"\n"))
            .unwrap();
        std::fs::set_permissions(&traced, std::fs::Permissions::from_mode(0o755)).unwrap();
        branch(&host, &repo, &r, false).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        host.programs.git = traced;
        assert_eq!(repository(&host, &repo, &r), Ok(None));
        let ran = std::fs::read_to_string(&trace).unwrap();
        assert!(ran.contains("git fetch"), "nothing traced: {ran}");
        assert!(!ran.contains("maintenance") && !ran.contains(" gc "), "{ran}");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
    }

    /// A clone that fails to build says why, at the step that failed; what it made is the
    /// caller's to delete.
    #[test]
    fn a_failed_build_says_why() {
        let (host, repo, mut r) = setup("fail");
        r.identity = Some(folder::make(&r).unwrap());
        // No branch made, and a start that isn't in the repository: nothing to check out.
        r.start = Some("0".repeat(40));
        let why = repository(&host, &repo, &r).unwrap_err();
        assert!(why.contains("fetching the repository into the clone failed"), "{why}");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
        // Fetched, but a file in the way of the checkout.
        let (host, repo, mut r) = setup("fail-checkout");
        branch(&host, &repo, &r, false).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        std::fs::write(r.path.join("README"), "in the way").unwrap();
        let why = repository(&host, &repo, &r).unwrap_err();
        assert!(why.starts_with("checking out the clone failed"), "{why}");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
    }

    /// No git on the host runs in a clone's repository for a project whose `.git` came to lead
    /// into one, by a link or a `gitdir:` file, or whose git folder names a clone's as its common
    /// folder: not the branch steps, nor the fetch a clone is made with, which would run
    /// git-upload-pack there.
    #[test]
    fn a_project_leading_into_a_clone_gets_no_host_git() {
        let (host, repo, mut r) = setup("led");
        branch(&host, &repo, &r, false).unwrap();
        let other = repo.parent().unwrap().join("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&host, &other, &["init", "-q"]);
        let mut c = crate::clone::tests::record(Stage::Ready);
        (c.path, c.real) = (other.clone(), std::fs::canonicalize(&other).unwrap());
        crate::clone::hand_over(&[c]);
        std::fs::rename(repo.join(".git"), repo.parent().unwrap().join("acme.git")).unwrap();
        std::os::unix::fs::symlink(other.join(".git"), repo.join(".git")).unwrap();
        let refused = |why: String| assert!(why.contains("own clone"), "{why}");
        refused(undo_branch(&host, &repo, &r).unwrap_err());
        r.identity = Some(folder::make(&r).unwrap());
        refused(repository(&host, &repo, &r).unwrap_err());
        assert!(!r.path.join(".git/config").exists(), "git ran in the clone being made");
        std::fs::remove_file(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git"), format!("gitdir: {}\n", other.join(".git").display()))
            .unwrap();
        refused(undo_branch(&host, &repo, &r).unwrap_err());
        // Its own git folder again, naming the clone's as its common folder, which git follows.
        std::fs::remove_file(repo.join(".git")).unwrap();
        std::fs::rename(repo.parent().unwrap().join("acme.git"), repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/commondir"), format!("{}\n", other.join(".git").display()))
            .unwrap();
        let named = |why: String| assert!(why.contains("/commondir names another"), "{why}");
        named(undo_branch(&host, &repo, &r).unwrap_err());
        named(repository(&host, &repo, &r).unwrap_err());
        assert!(!r.path.join(".git/config").exists(), "git ran in the clone being made");
        // Relative, as git joins it onto the git folder.
        std::fs::write(repo.join(".git/commondir"), "../../other/.git\n").unwrap();
        named(undo_branch(&host, &repo, &r).unwrap_err());
        // Read whole, as git reads it: a space at the end is part of the name git uses, here an
        // entry that leads into the clone; a second line, which git would read as part of it too,
        // names nothing taskman follows.
        for (pointer, entry) in [(". \n", ". "), (".\nX\n", ".\nX")] {
            std::fs::write(repo.join(".git/commondir"), pointer).unwrap();
            let link = repo.join(".git").join(entry);
            std::os::unix::fs::symlink(other.join(".git"), &link).unwrap();
            named(undo_branch(&host, &repo, &r).unwrap_err());
            std::fs::remove_file(link).unwrap();
        }
        std::fs::remove_file(repo.join(".git/commondir")).unwrap();
        // A `.git` file whose path ends in a space, which git keeps: a link into the clone.
        let real = repo.parent().unwrap().join("acme.git");
        std::fs::rename(repo.join(".git"), &real).unwrap();
        let spaced = repo.parent().unwrap().join("acme.git ");
        std::os::unix::fs::symlink(other.join(".git"), spaced).unwrap();
        std::fs::write(repo.join(".git"), format!("gitdir: {} \n", real.display())).unwrap();
        let why = undo_branch(&host, &repo, &r).unwrap_err();
        assert!(why.contains("a sandboxed session's own clone"), "{why}");
        // One with a second line names nothing.
        std::fs::write(repo.join(".git"), format!("gitdir: {}\nX\n", real.display())).unwrap();
        let why = undo_branch(&host, &repo, &r).unwrap_err();
        assert!(why.contains("names no folder git and taskman read alike"), "{why}");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
        crate::clone::forget_guard();
    }

    /// The fetch takes the user's git folder as it is (`git-upload-pack --strict`): a `.git` in
    /// it, which upload-pack would otherwise try first, isn't where the clone comes from.
    #[test]
    fn the_fetch_takes_the_git_folder_as_it_is() {
        let (host, repo, mut r) = setup("strict");
        let other = repo.parent().unwrap().join("other");
        std::fs::create_dir_all(&other).unwrap();
        git(&host, &other, &["init", "-q", "-b", "main"]);
        git(&host, &other, &["commit", "-q", "--allow-empty", "-m", "other"]);
        let gitdir = format!("gitdir: {}\n", other.join(".git").display());
        std::fs::write(repo.join(".git/.git"), gitdir).unwrap();
        branch(&host, &repo, &r, false).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        assert_eq!(repository(&host, &repo, &r), Ok(None));
        assert_eq!(git(&host, &r.path, &["rev-parse", "HEAD"]), r.start.clone().unwrap());
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
    }

    /// git in the user's repository finds nothing for itself: its git and common folders are
    /// named, resolved.
    #[test]
    fn user_git_names_the_git_folders() {
        let (host, repo, _) = setup("named");
        let cmd = user_git(&host, &repo).unwrap();
        let env = |name: &str| {
            let found = cmd.get_envs().find(|(k, _)| *k == std::ffi::OsStr::new(name));
            found.and_then(|(_, v)| v).map(PathBuf::from)
        };
        let real = std::fs::canonicalize(repo.join(".git")).unwrap();
        assert_eq!(env("GIT_DIR"), Some(real.clone()));
        assert_eq!(env("GIT_COMMON_DIR"), Some(real));
    }

    /// git before 2.30 says a remote isn't there in words only, with the code every failure has.
    #[test]
    fn no_such_remote_is_told_on_every_git() {
        assert!(no_such_remote(Some(2), "error: No such remote 'origin'"));
        assert!(no_such_remote(Some(128), "fatal: No such remote 'origin'\n"));
        assert!(!no_such_remote(Some(128), "fatal: bad config variable 'remote.origin.url'"));
        // Not the words in a path git names.
        let path = "fatal: bad config line 1 in file /src/No such remote 'origin'/.git/config";
        assert!(!no_such_remote(Some(128), path));
        assert!(!no_such_remote(Some(1), "fatal: No such remote 'origin'"));
        assert!(!no_such_remote(Some(1), ""));
        assert!(!no_such_remote(None, ""));
    }

    /// An object git's check refuses is said to be that, and nothing else is: not a path that
    /// holds the word.
    #[test]
    fn an_object_git_refuses_says_so() {
        let (host, repo, mut r) = setup("fsck");
        let tree = git(&host, &repo, &["rev-parse", "main^{tree}"]);
        let bad =
            format!("tree {tree}\nauthor t <t@e> 1 +99999999\ncommitter t <t@e> 1 +0000\n\nx\n");
        let path = repo.parent().unwrap().join("bad-commit");
        std::fs::write(&path, bad).unwrap();
        let args = ["hash-object", "-t", "commit", "--literally", "-w", &path.to_string_lossy()];
        let commit = git(&host, &repo, &args);
        git(&host, &repo, &["update-ref", "refs/heads/main", &commit]);
        r.start = Some(commit);
        branch(&host, &repo, &r, false).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        let why = repository(&host, &repo, &r).unwrap_err();
        assert!(why.contains("git's check of each object"), "{why}");
        assert_eq!(folder::delete(&r, At::Path, true), Ok(Gone::Removed));
        assert!(fsck_refused("fatal: fsck error in packed object"));
        assert!(fsck_refused("error in object: unshallow"));
        assert!(!fsck_refused(
            "fatal: '/home/u/fsck-tools/acme' does not appear to be a git repository"
        ));
    }
}
