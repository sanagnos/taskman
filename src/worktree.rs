//! Creating a ticket's worktree: its branch and folder names from the project's formats, and the
//! git commands that make it.

use crate::resume::{self, Hold};
use crate::store::Provider;
use crate::{git, github, proc, untrusted};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The tracker's own branch name: Linear's `branchName`, or `{KEY}-{slug}` for Jira.
pub const TRACKER: &str = "{tracker}";
/// Beside the main checkout, like `git worktree add ../acme-web-ENG-52`.
pub const BESIDE: &str = "../{repo}-{KEY}";
/// Where `claude --worktree` puts them.
pub const INSIDE: &str = ".claude/worktrees/{KEY}";

pub const BRANCH_PRESETS: [&str; 3] = [TRACKER, "{KEY}-{slug}", "feature/{KEY}-{slug}"];

/// Checks a branch format: known placeholders only, and the ticket in it, so the tracker and
/// taskman can link the branch.
pub fn check_format(format: &str) -> Result<(), String> {
    let known = ["{tracker}", "{KEY}", "{key}", "{slug}"];
    let mut rest = format;
    while let Some(i) = rest.find('{') {
        let end = rest[i..].find('}').map(|j| i + j + 1).unwrap_or(rest.len());
        let p = &rest[i..end];
        if !known.contains(&p) {
            return Err(format!("{p} isn't a placeholder here; use {}", known.join(" ")));
        }
        rest = &rest[end..];
    }
    if [TRACKER, "{KEY}", "{key}"].iter().any(|k| format.contains(k)) {
        Ok(())
    } else {
        Err("Put {KEY} or {tracker} in the branch, so the tracker can link it".into())
    }
}

/// A ticket's branch. `title` is the issue's title and `tracker_branch` Linear's name for the
/// branch; either is empty when unknown (Jira has no branch name, or the issue couldn't
/// be fetched). A tracker's name a brief couldn't carry (`untrusted::branch`) isn't used.
pub fn branch_name(
    format: &str,
    provider: Option<Provider>,
    key: &str,
    title: &str,
    tracker_branch: &str,
) -> String {
    let tracker = match provider {
        // Linear's `branchName`, say, or a Local files ticket's file name.
        Some(p) if p.branch_source().is_some() && untrusted::branch(tracker_branch).is_some() => {
            tracker_branch.to_string()
        }
        // Jira links branches by the key in capitals; lowercase keys don't link.
        _ => "{KEY}-{slug}".to_string(),
    };
    let name = format
        .replace(TRACKER, &tracker)
        .replace("{KEY}", &key.to_uppercase())
        .replace("{key}", &key.to_lowercase())
        .replace("{slug}", &slug(title));
    // An unknown title leaves `ENG-52-`; keep `ENG-52`.
    name.trim_end_matches(['-', '_', '/', '.']).to_string()
}

/// A title as a branch word: lowercase letters and digits joined by dashes, apostrophes dropped
/// (`tracker's` → `trackers`, as Linear does), cut at a word to stay readable.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars().filter(|c| !matches!(c, '\'' | '’')) {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.len() <= 50 {
        return out.to_string();
    }
    match out[..=50].rfind('-') {
        Some(i) => out[..i].to_string(),
        None => out[..50].to_string(),
    }
}

/// The ticket's folder: `BESIDE` or `INSIDE` filled in for the main checkout `repo`.
pub fn folder_path(format: &str, repo: &Path, key: &str) -> PathBuf {
    let name = repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let path = repo.join(format.replace("{repo}", &name).replace("{KEY}", &key.to_uppercase()));
    // `~/src/acme-web/../acme-web-ENG-52` reads as `~/src/acme-web-ENG-52`.
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => _ = out.pop(),
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// What `create` made.
#[derive(Debug)]
pub struct Created {
    pub path: PathBuf,
    pub branch: String,
    /// Something worth saying, like starting from the local HEAD because the fetch failed.
    pub note: Option<String>,
    /// It started from the base branch `create` was given.
    pub stacked: bool,
    /// taskman made it: git did now, or a try that a quit cut short did (`create`'s `ours`).
    /// False when the folder already was the branch's worktree otherwise: someone else's, which
    /// closing the ticket must never remove.
    pub made: bool,
    /// git made its branch now, new from the start point: taskman's, not one that was there.
    pub branch_made: bool,
}

/// Creates the worktree at `folder` on `branch`: the branch if it exists locally or on origin,
/// else a new one after a fetch, from `base` (another ticket's branch, see `start_point`) or
/// origin's default branch (the local HEAD without a remote or when the fetch fails). A base
/// that's gone everywhere, most likely merged and deleted, falls back to the default branch. A
/// folder that exists is used only if it is already that branch's worktree, and counts as made
/// only when `ours`: taskman started making it there before, and quit before it heard back.
/// Slow: it fetches.
pub fn create(
    repo: &Path,
    folder: &Path,
    branch: &str,
    base: Option<&str>,
    ours: bool,
) -> Result<Created, String> {
    let done = |note, stacked, made, branch_made| {
        let (path, branch) = (folder.to_path_buf(), branch.to_string());
        Ok(Created { path, branch, note, stacked, made, branch_made })
    };
    // Where the worktree's folder is, before the fetch, which takes a while (`not_plain`).
    let led = folder.parent().map(leads_to);
    // Never at, in or around a sandboxed session's clone, as written or where it leads.
    crate::clone::apart(folder)?;
    if let (Some(led), Some(name)) = (&led, folder.file_name()) {
        crate::clone::apart(&led.join(name))?;
    }
    let list = github::worktrees(repo).unwrap_or_default();
    let listed = list.iter().find(|w| same_path(&w.path, folder));
    if !folder.exists()
        && let Some(w) = listed
    {
        // Removed by hand: git still lists it, and adds none in its place until it's let go.
        // There's nothing in it to lose.
        let f = folder.to_string_lossy();
        let out =
            git::command(repo).and_then(|mut git| changing(git.args(["worktree", "remove", &f])));
        if !ok(&out) {
            return Err(match (&w.locked, out) {
                (Some(_), _) => format!(
                    "git keeps {} as a locked worktree; {}",
                    untrusted::path(folder),
                    git_to_copy(repo, "worktree unlock", folder, "unlock it")
                ),
                (None, Ok(o)) => git_error(&o),
                (None, Err(e)) => git::why(&e),
            });
        }
    } else if folder.exists() {
        match listed {
            // Left by a `git worktree add` that was killed or stopped at the time limit.
            Some(w) if w.unfinished() => remove_unfinished(repo, folder)?,
            Some(w) if w.branch.as_deref() == Some(branch) => {
                return done(None, false, ours, false);
            }
            _ => {
                return Err(format!(
                    "{} already exists; move it, or change Folder in Project settings",
                    untrusted::path(folder)
                ));
            }
        }
    }
    if !ok(&git(repo, &["check-ref-format", "--branch", branch])) {
        return Err(format!(
            "{branch} isn't a valid branch name; change Branch in Project settings"
        ));
    }
    exclude_if_inside(repo, folder);
    let has_origin = ok(&git(repo, &["remote", "get-url", "origin"]));
    let fetched = has_origin.then(|| fetch(repo));
    let f = folder.to_string_lossy();
    let Start { from, note, stacked } = start_of(repo, branch, base, fetched.as_ref());
    // Checked again here, after the fetch, as git creates the folder: one that appeared meanwhile,
    // or a link put on the way to it, would have git check the branch out wherever the link leads.
    // A session can write the main checkout, `.claude/worktrees/` included, where inside worktrees
    // go.
    if let Some(why) = not_plain(folder, led.as_deref()) {
        return Err(why);
    }
    let out = match &from {
        StartFrom::Local => add(repo, &[&f, branch]),
        // The full ref: a local branch named `origin/<branch>` makes `origin/<branch>` ambiguous.
        StartFrom::Origin => add(repo, &["--track", "-b", branch, &f, &origin_ref(branch)]),
        StartFrom::New(start) => add(repo, &["--no-track", "-b", branch, &f, start]),
    };
    let err = match out {
        Ok(o) if o.status.success() => {
            return done(note, stacked, true, matches!(from, StartFrom::New(_)));
        }
        Ok(o) => git_error(&o),
        Err(e) => git::why(&e),
    };
    // git cleans up after a failure of its own, but one stopped at the time limit leaves the
    // worktree half-made. The branch stays: the next try checks it out.
    let list = github::worktrees(repo).unwrap_or_default();
    let left = match list.iter().find(|w| same_path(&w.path, folder)) {
        // Not where the worktree was made any more, so what's there isn't this call's.
        Some(w) if w.unfinished() && folder.parent().map(leads_to) != led => still_there(folder),
        Some(w) if w.unfinished() => remove_unfinished(repo, folder).err(),
        Some(_) => None,
        // Unknown to git, so nothing says it's what this call made.
        None => still_there(folder),
    };
    Err(left.map_or(err.clone(), |left| format!("{err}; {left}")))
}

/// What to say of `folder` when it's still there after git failed to make or remove a worktree in
/// it and nothing says that it's taskman's to delete. None when it's gone.
fn still_there(folder: &Path) -> Option<String> {
    std::fs::symlink_metadata(folder).ok()?;
    let f = untrusted::path(folder);
    Some(format!("{f} is still there: look in it, move or delete it, then try again"))
}

/// Whether `branch` is still taskman's for its ticket, out of a clone whose `set` ref is `set`
/// (`clone::make::branch`): only where that says taskman last put it, as one moved since is the
/// user's. With no such ref, `known` says: what was carried over to a clone that never had one.
pub fn still_ours(repo: &Path, branch: &str, set: Option<&str>, known: bool) -> bool {
    let at = |name: &str| {
        let out = git(repo, &["rev-parse", "--verify", "--quiet", name]).ok()?;
        out.status.success().then_some(out.stdout)
    };
    match set.and_then(at) {
        Some(set) => at(&format!("refs/heads/{branch}")) == Some(set),
        None => known,
    }
}

/// Where a ticket's branch comes from (`start_of`).
enum StartFrom {
    /// It's there locally.
    Local,
    /// Only on origin: the local one is made from it, tracking it.
    Origin,
    /// A new branch, at this ref (another ticket's branch, the default branch or `HEAD`).
    New(String),
}

/// Where a ticket's branch starts, what to say about it, and whether it's stacked on its base.
struct Start {
    from: StartFrom,
    note: Option<String>,
    stacked: bool,
}

fn origin_ref(branch: &str) -> String {
    format!("refs/remotes/origin/{branch}")
}

/// The rules a ticket's branch starts by, for a worktree (`create`) and a sandboxed clone
/// (`starting_commit`) alike: the branch where it is, locally then on origin; else a new one from
/// `base` (`start_point`), or origin's default branch after a fetch that worked, or else the local
/// HEAD. `fetched` is the fetch's result where there's an origin.
fn start_of(
    repo: &Path,
    branch: &str,
    base: Option<&str>,
    fetched: Option<&Result<(), String>>,
) -> Start {
    let has_origin = fetched.is_some();
    let exists = |r: &str| ok(&git(repo, &["rev-parse", "--verify", "--quiet", r]));
    let found = |from| Start { from, note: None, stacked: false };
    if exists(&format!("refs/heads/{branch}")) {
        return found(StartFrom::Local);
    }
    if has_origin && exists(&origin_ref(branch)) {
        return found(StartFrom::Origin);
    }
    let mut note = None;
    let start = base.and_then(|b| {
        let start = start_point(repo, b, has_origin);
        if start.is_none() {
            note = Some(format!("{b} is gone (merged?), so it starts from the default branch"));
        }
        start
    });
    let stacked = start.is_some();
    let fetched_ok = matches!(fetched, Some(Ok(())));
    let start = match start.or_else(|| fetched_ok.then(|| default_branch(repo)).flatten()) {
        Some(b) => b,
        None => {
            if let Some(fetched) = fetched {
                let why = fetched.as_ref().err().map(|w| format!(": {w}")).unwrap_or_default();
                note =
                    Some(format!("couldn't fetch origin, so it starts from your local HEAD{why}"));
            }
            "HEAD".into()
        }
    };
    Start { from: StartFrom::New(start), note, stacked }
}

/// Where a sandboxed ticket's clone's branch starts, as `create` would start a worktree's
/// (`start_of`).
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(dead_code, reason = "only sandboxed sessions use it, on Linux; tested everywhere")
)]
#[derive(Clone, Debug, PartialEq)]
pub struct Starting {
    /// The commit, resolved.
    pub commit: String,
    /// What the ticket says about where it started, as `Created::note`.
    pub note: Option<String>,
    /// Whether it starts from `base`.
    pub stacked: bool,
    /// The branch is only on origin: the one made from it tracks it, as a worktree's does.
    pub track: bool,
}

/// Where a clone's `branch` starts (`Starting`): what `create` would check out, as a commit, made
/// nowhere. Slow: it fetches.
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(dead_code, reason = "only sandboxed sessions use it, on Linux; tested everywhere")
)]
pub fn starting_commit(repo: &Path, branch: &str, base: Option<&str>) -> Result<Starting, String> {
    if !ok(&git(repo, &["check-ref-format", "--branch", branch])) {
        return Err(format!(
            "{branch} isn't a valid branch name; change Branch in Project settings"
        ));
    }
    let has_origin = ok(&git(repo, &["remote", "get-url", "origin"]));
    let fetched = has_origin.then(|| fetch(repo));
    let Start { from, note, stacked } = start_of(repo, branch, base, fetched.as_ref());
    let at = match &from {
        StartFrom::Local => format!("refs/heads/{branch}"),
        StartFrom::Origin => origin_ref(branch),
        StartFrom::New(start) => start.clone(),
    };
    let commit = rev(repo, &format!("{at}^{{commit}}"))
        .ok_or_else(|| format!("{at} isn't a commit to start from"))?;
    Ok(Starting { commit, note, stacked, track: matches!(from, StartFrom::Origin) })
}

/// Why a worktree can't be created at `folder` now: something is there, or its folder is no
/// longer where it was when the making began (`led`, from `leads_to`), as when a folder on the way
/// became a link meanwhile. None when it can. A link that was there all along is the user's own
/// (a `.claude` kept elsewhere), and the worktree goes where it leads, as git puts it.
fn not_plain(folder: &Path, led: Option<&Path>) -> Option<String> {
    if std::fs::symlink_metadata(folder).is_ok() {
        return Some(format!(
            "{} appeared while the worktree was being made; move it, then add the ticket again",
            untrusted::path(folder)
        ));
    }
    let now = folder.parent().map(leads_to);
    (now.as_deref() != led).then(|| {
        format!(
            "the way to {} changed while the worktree was being made (a folder on it became a link, or was moved), so nothing was made; add the ticket again",
            untrusted::path(folder)
        )
    })
}

/// Where `path` leads: its links followed as far as it exists, and the rest as written, so a
/// folder not made yet is the same place once it's made as a folder.
fn leads_to(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    for at in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(real, |path, name| path.join(name));
        }
        rest.extend(at.file_name());
    }
    path.to_path_buf()
}

/// `git worktree add` with `args`. In English, as git locks the worktree with "initializing" in
/// the user's language until its files are checked out, and that's how `Worktree::unfinished`
/// knows one that was stopped.
fn add(repo: &Path, args: &[&str]) -> std::io::Result<Output> {
    let mut git = git::command(repo)?;
    proc::run_past_quit(git.args(["worktree", "add"]).args(args).env("LC_ALL", "C"), add_limit())
}

/// [`GIT_LIMIT`], or in a test the limit its thread set.
fn add_limit() -> Duration {
    #[cfg(test)]
    if let Some(limit) = tests::ADD_LIMIT.get() {
        return limit;
    }
    GIT_LIMIT
}

/// Removes a worktree whose `git worktree add` never finished, so it can be made again. Its
/// checkout never finished, so it holds no work; git keeps it locked, so it takes two `--force`s.
/// Never through a link at `folder`, which leads to a worktree made somewhere else.
fn remove_unfinished(repo: &Path, folder: &Path) -> Result<(), String> {
    crate::clone::clear_of(folder)?;
    if std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_symlink()) {
        return Err(format!(
            "{} is a link to a worktree git never finished making; delete the link, then try again",
            untrusted::path(folder)
        ));
    }
    let f = folder.to_string_lossy();
    let removed = git::command(repo)
        .and_then(|mut git| changing(git.args(["worktree", "remove", "--force", "--force", &f])));
    if ok(&removed) {
        return Ok(());
    }
    // git lets go of a worktree even when it couldn't delete all of its folder, and then the
    // command below would only say that it isn't one.
    if let Some(list) = github::worktrees(repo)
        && !list.iter().any(|w| same_path(&w.path, folder))
    {
        return still_there(folder).map_or(Ok(()), Err);
    }
    Err(format!(
        "{} is a worktree git never finished making; {}",
        untrusted::path(folder),
        git_to_copy(repo, "worktree remove --force --force", folder, "remove it")
    ))
}

/// What to run to `act` on worktree `folder` of `repo`, for the user to copy: `act with git -C
/// <repo> <args> <folder>`. The command names the real folders, quoted for the shell, so a folder
/// is left out of it when it holds a character `untrusted::path` would have to escape, which a
/// copied command would get wrong; that includes a backslash, which fish reads as an escape even
/// in single quotes. Then it says how to find the folder.
fn git_to_copy(repo: &Path, args: &str, folder: &Path, act: &str) -> String {
    let plain = |p: &Path| p.to_str().filter(|s| !untrusted::hides(s)).map(resume::quote);
    match (plain(repo), plain(folder)) {
        (Some(r), Some(f)) => format!("{act} with git -C {r} {args} {f}"),
        (Some(r), None) => {
            format!(
                "{act} with git -C {r} {args} FOLDER, taking FOLDER from git -C {r} worktree list"
            )
        }
        _ => format!(
            "{act} with git {args} FOLDER in the repository, taking FOLDER from git worktree list"
        ),
    }
}

/// Where a branch stacked on `base` starts: the newer of the local branch and origin's copy, as
/// the base ticket's session may not have pushed its latest commits, or someone else may have
/// pushed more. When the two have diverged, origin's, which the stacked PR targets. None when the
/// branch is in neither place.
pub fn start_point(repo: &Path, base: &str, has_origin: bool) -> Option<String> {
    let exists = |r: &str| ok(&git(repo, &["rev-parse", "--verify", "--quiet", r]));
    let local = format!("refs/heads/{base}");
    let remote = format!("refs/remotes/origin/{base}");
    match (exists(&local), has_origin && exists(&remote)) {
        (true, true) if ok(&git(repo, &["merge-base", "--is-ancestor", &remote, &local])) => {
            Some(local)
        }
        (_, true) => Some(remote),
        (true, false) => Some(local),
        (false, false) => None,
    }
}

/// Whether a ticket's worktree can be removed without losing work, checked when the ticket closes.
#[derive(Debug, PartialEq)]
pub struct RemoveCheck {
    pub path: PathBuf,
    /// What removing it would lose, like "2 uncommitted files". Removal is offered only when empty.
    pub problems: Vec<String>,
    /// The local branch to delete with it: merged, so its work is on the default branch or in
    /// the merged PR.
    pub branch: Option<String>,
    /// Why a merged branch the worktree is on stays, for removal to say: it isn't the ticket's
    /// (`for_ticket`), like `kept branch eng-52-v2: it isn't the ticket's branch (eng-52)`.
    pub kept_branch: Option<String>,
    /// The worktree's HEAD, the commit the check found nothing missing from.
    pub head: String,
    /// Ignored files and folders removing it would delete, like `.env` or `data.db`, as git
    /// reports them (a folder holding only ignored files as `name/`); rebuildable caches left out
    /// (`tagged_cache`). Removal is offered only when empty, unless the user chooses to delete
    /// them.
    pub ignored: Vec<String>,
    /// Its commits on no remote, the last of `problems`: kept when the branch is
    /// (`keeping_branch`).
    pub unpushed: bool,
    /// The branch its HEAD names, None when detached or unread (`own_branch`).
    pub on: Option<String>,
    /// Removed with this branch kept, its commits too (`keeping_branch`): `remove` checks again
    /// the same way.
    pub keeps_branch: Option<String>,
}

impl RemoveCheck {
    /// The check for removing the worktree and keeping branch `ours`, as a session restarted in
    /// a clone on it does: its commits stay on that branch, so only what isn't committed is lost.
    /// Unless the worktree isn't on it (detached, or on another branch): then its commits may be
    /// on no branch that's kept, and count as before.
    pub fn keeping_branch(mut self, ours: &str) -> Self {
        if self.on.as_deref() == Some(ours) {
            if std::mem::take(&mut self.unpushed) {
                self.problems.pop();
            }
        } else {
            let on =
                self.on.as_deref().map_or("no branch".into(), |b| untrusted::line(b).to_string());
            self.problems.push(format!("its checkout on {on}, not {}", untrusted::line(ours)));
        }
        self.branch = None;
        self.kept_branch = None;
        self.keeps_branch = Some(ours.to_string());
        self
    }

    /// The check for a ticket whose branch is `ours`, as taskman recorded it: the branch goes
    /// with the worktree only if it's that one, never another the session checked out there
    /// (main, say). Every removal of a ticket's worktree passes its check through this.
    pub fn for_ticket(mut self, ours: Option<&str>) -> Self {
        if self.branch.as_deref() != ours
            && let Some(b) = self.branch.take()
        {
            let ours = ours.map(|o| format!(" ({})", untrusted::line(o))).unwrap_or_default();
            let b = untrusted::line(&b);
            self.kept_branch = Some(format!("kept branch {b}: it isn't the ticket's branch{ours}"));
        }
        self
    }

    /// Nothing removing it would lose.
    pub fn safe(&self) -> bool {
        self.problems.is_empty() && self.ignored.is_empty()
    }

    /// Only ignored files stand in the way: removal is offered as deleting them.
    pub fn safe_but_ignored(&self) -> bool {
        self.problems.is_empty() && !self.ignored.is_empty()
    }

    /// Why it stays, like "it has 1 untracked file, ignored files: .env and data.db".
    pub fn kept_because(&self) -> String {
        let mut why = self.problems.clone();
        if !self.ignored.is_empty() {
            why.push(format!("ignored files: {}", some_of(&self.ignored)));
        }
        format!("it has {}", why.join(", "))
    }
}

/// Up to three names, `a, b and c`, or the first two and how many more: `a, b and 2 more`.
/// Cleaned onto one line each, as a file's name can hold anything.
pub fn some_of(names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|n| untrusted::line(n)).collect();
    match names.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [a, b, _, _, ..] => format!("{a}, {b} and {} more", names.len() - 2),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Checks the worktree at `path` for anything removing it would lose: uncommitted, untracked or
/// ignored files (`git status` leaves ignored ones out, and `git worktree remove` deletes them
/// without asking), what an operation stopped part-way holds (`stopped`), and commits that are on
/// no remote (with no remote at all, not on the main checkout's branch, or on no other branch
/// while that's detached) and not in `merged`, the head commit of the ticket's merged PR (a squash
/// merge leaves the branch's own commits on no remote once GitHub deletes the branch, but commits
/// made after the merge are in neither). Ok(None) when
/// there's no worktree there to remove; Err when git couldn't be run or failed, with what went
/// wrong, since the folder stays then and the reply says why. Local git only, but a dozen calls,
/// some reading the whole index or every ignored folder: seconds on a big worktree, so the dialog
/// runs it on a thread (`App::confirm_close`).
pub fn removal_check(
    repo: &Path,
    path: &Path,
    merged: Option<&str>,
) -> Result<Option<RemoveCheck>, String> {
    let list = checked(repo, &["worktree", "list", "--porcelain"])?;
    let list = github::parse_worktrees(&String::from_utf8_lossy(&list.stdout));
    // The main checkout is never removed, whatever the ticket thinks.
    if !list.iter().skip(1).any(|w| same_path(&w.path, path)) {
        return Ok(None);
    }
    let head = checked_in(repo, path, &["rev-parse", "--verify", "HEAD"])?;
    let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
    // Asked for outright, since the repository's settings can hide work from `git status`:
    // `status.showUntrackedFiles=no` (common in big monorepos) leaves new files out, and
    // `diff.ignoreSubmodules` a submodule's new commit. `ls-files` and `rev-list` below read no
    // such setting.
    let status = checked_in(repo, path, &STATUS)?;
    let status = String::from_utf8_lossy(&status.stdout);
    let untracked = status.lines().filter(|l| l.starts_with("??")).count();
    let changed = status.lines().count() - untracked;
    let Unseen { hidden, nested, unlisted } = unseen(repo, path)?;
    let stopped = stopped(repo, path)?;
    let ignored = ignored(repo, path)?;
    // A PR head this clone never fetched proves nothing: count against the remotes alone.
    let pr_head = merged
        .filter(|oid| !oid.is_empty() && oid.chars().all(|c| c.is_ascii_hexdigit()))
        .and_then(|oid| rev(repo, &format!("{oid}^{{commit}}")));
    // Without a remote nothing is ever pushed: a commit is safe once it's on the main checkout's
    // branch, where the worktree started (`create`) and where it's merged locally.
    let remotes = checked(repo, &["remote"])?;
    let local = String::from_utf8_lossy(&remotes.stdout).trim().is_empty();
    let base = if local { checkout_branch(repo) } else { local_default_branch(repo) };
    let branch = own_branch(repo, path);
    let on = branch.clone();
    let mut args = vec!["rev-list", "--count", head.as_str(), "--not"];
    let own = branch.as_ref().map(|b| format!("--exclude={b}"));
    match (local, &base) {
        (false, _) => args.push("--remotes"),
        (true, Some(b)) => args.push(b),
        // A detached main checkout is on no branch: a commit on another one isn't lost.
        (true, None) => args.extend(own.as_deref().into_iter().chain(["--branches"])),
    }
    args.extend(pr_head.as_deref());
    let o = checked_in(repo, path, &args)?;
    let unpushed: usize = String::from_utf8_lossy(&o.stdout).trim().parse().unwrap_or(1);
    let plural = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let mut problems = Vec::new();
    if changed > 0 {
        problems.push(plural(changed, "uncommitted file"));
    }
    if untracked > 0 {
        problems.push(plural(untracked, "untracked file"));
    }
    if !hidden.is_empty() {
        let mut kinds: Vec<&str> = hidden.iter().map(|(_, kind)| *kind).collect();
        kinds.sort_unstable();
        kinds.dedup();
        let what = plural(hidden.len(), "changed file");
        problems.push(format!("{what} hidden from git status ({})", kinds.join(", ")));
    }
    // Never removed unasked: nothing here looked inside one, so its work would go unseen.
    match nested.len() {
        0 => {}
        1 => problems.push("1 nested repository (not checked)".into()),
        n => problems.push(format!("{n} nested repositories (not checked)")),
    }
    if !unlisted.is_empty() {
        let folders = if unlisted.len() == 1 { "a submodule folder" } else { "submodule folders" };
        problems.push(format!("files in {folders} never checked out ({})", some_of(&unlisted)));
    }
    problems.extend(stopped.map(str::to_string));
    if unpushed > 0 {
        problems.push(match (local, &base) {
            (false, _) => plural(unpushed, "unpushed commit"),
            (true, Some(b)) => {
                format!("{} not on {} (no remote)", plural(unpushed, "commit"), short_branch(b))
            }
            (true, None) => {
                format!("{} on no other branch (no remote)", plural(unpushed, "commit"))
            }
        });
    }
    let within = |tip: &str| ok(&git(repo, &["merge-base", "--is-ancestor", &head, tip]));
    let merged = pr_head.as_deref().is_some_and(within) || base.as_deref().is_some_and(within);
    let branch = branch.filter(|_| merged);
    let check = RemoveCheck {
        path: path.to_path_buf(),
        problems,
        branch,
        kept_branch: None,
        head,
        ignored,
        unpushed: unpushed > 0,
        on,
        keeps_branch: None,
    };
    Ok(Some(check))
}

/// The branch the worktree at `path` is on, by the name its HEAD gives: None when it's detached
/// or can't be read, and then the branch stays. Not `worktree list`'s, which follows a branch
/// that's a link to another (`git symbolic-ref refs/heads/eng-5 refs/heads/main`) and names the
/// one it leads to, so removal would delete main. Read from the HEAD file in the worktree's git
/// folder, one level as git writes it, since `symbolic-ref --no-recurse` needs git 2.39; a
/// reftable repository keeps a stub there, and its git (2.45 or newer) has the option.
fn own_branch(repo: &Path, path: &Path) -> Option<String> {
    let ask = |args: &[&str]| {
        let o = git::run_in(repo, path, args, GIT_LIMIT).ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let r = match ask(&["config", "--get", "extensions.refStorage"]) {
        Some(format) if format.eq_ignore_ascii_case("reftable") => {
            ask(&["symbolic-ref", "--quiet", "--no-recurse", "HEAD"])?
        }
        _ => {
            let dir = ask(&["rev-parse", "--absolute-git-dir"])?;
            head_file(&Path::new(&dir).join("HEAD"))?.strip_prefix("ref:")?.trim().to_string()
        }
    };
    r.strip_prefix("refs/heads/").map(str::to_string)
}

/// What a HEAD file at `path` says, as `tagged_cache` reads its tag: a regular file only, never
/// what a link in its place leads to (git hasn't written a linked HEAD in years, and the branch
/// then stays), opened without waiting, as a named pipe would hold the check up for good, and no
/// more of it than a HEAD holds, as one could lead to `/dev/zero`.
fn head_file(path: &Path) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut head = std::fs::OpenOptions::new();
    head.read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let f = head.open(path).ok().filter(|f| f.metadata().is_ok_and(|m| m.is_file()))?;
    let mut text = String::new();
    f.take(4096).read_to_string(&mut text).ok()?;
    Some(text)
}

/// Runs git in `dir` for the removal check. Err says what went wrong, as the reply shows it:
/// git couldn't be run, or refused (`git_error`).
fn checked(dir: &Path, args: &[&str]) -> Result<Output, String> {
    checked_in(dir, dir, args)
}

/// [`checked`] in `dir`, `repo`'s main checkout or one of its worktrees (`git::command_in`).
fn checked_in(repo: &Path, dir: &Path, args: &[&str]) -> Result<Output, String> {
    match git::run_in(repo, dir, args, GIT_LIMIT) {
        Ok(o) if o.status.success() => Ok(o),
        Ok(o) => Err(format!("git {} failed: {}", args[0], git_error(&o))),
        Err(e) => Err(git::why(&e)),
    }
}

/// `git status` as the removal check reads it, whatever the repository's settings hide. A
/// repository inside the worktree (a submodule, or one a session made and added) is compared by
/// its commit alone (`dirty`): to see what changed inside one, git runs there under that
/// repository's own configuration, which names commands for it to run (a file monitor, a clean
/// filter). A session can write such a configuration, so one its CLI confines to its folder would
/// have its command run outside, as the user, when the ticket closes. What's inside one is
/// reported unread (`Unseen::nested`).
const STATUS: [&str; 4] =
    ["status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=dirty"];

/// What the index of a worktree says that `git status` (`STATUS`) doesn't show.
struct Unseen {
    /// Tracked files whose edits it doesn't show, with what hides them: marked assume-unchanged
    /// (`git update-index --assume-unchanged`, or every file under `core.ignoreStat`) or
    /// skip-worktree (by hand, or by a sparse checkout), as people keep local edits to config
    /// files.
    hidden: Vec<(PathBuf, &'static str)>,
    /// Repositories inside it that the index records and that are there on disk: a submodule
    /// that's checked out, or a repository made in the worktree and added. git wasn't asked
    /// what's in them (`STATUS`), so they can't be called safe to remove.
    nested: Vec<PathBuf>,
    /// Folders of submodules never checked out that hold something all the same, or can't be
    /// read: git shows nothing of what's in one, whatever it's asked.
    unlisted: Vec<String>,
}

/// Reads the index of the worktree at `path` for what `git status` leaves out (`Unseen`). git never
/// looks at a hidden file, but `git worktree remove` deletes it like any other, so each one on
/// disk is read and hashed against the index; one that isn't on disk (a sparse checkout leaves
/// most skip-worktree files out) holds nothing to lose. A nested repository counts once it has a
/// `.git` of its own; the folder of one that was never checked out holds nothing while it's empty,
/// as git makes it, but a file written there is in no `git status`. Err when git fails, with why.
fn unseen(repo: &Path, path: &Path) -> Result<Unseen, String> {
    use std::os::unix::ffi::OsStrExt;
    let o = checked_in(repo, path, &["ls-files", "-z", "-v", "-s"])?;
    // `h 100644 <blob> 0\t<file>`: a lowercase tag is assume-unchanged, `S` skip-worktree.
    let mut flagged = Vec::new();
    let mut nested = Vec::new();
    let mut unlisted = Vec::new();
    for entry in o.stdout.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let Some(tab) = entry.iter().position(|&b| b == b'\t') else { continue };
        let head = String::from_utf8_lossy(&entry[..tab]);
        let mut words = head.split(' ');
        let (Some(tag), Some(mode), Some(blob)) = (words.next(), words.next(), words.next()) else {
            continue;
        };
        let file = PathBuf::from(std::ffi::OsStr::from_bytes(&entry[tab + 1..]));
        // A repository's entry, whatever its tag: never hashed, and never entered.
        if mode == "160000" {
            let folder = path.join(&file);
            if folder.join(".git").symlink_metadata().is_ok() {
                nested.push(file);
            } else if !holds_nothing(&folder) {
                unlisted.push(file.to_string_lossy().into_owned());
            }
            continue;
        }
        let kind = match tag {
            "S" => "skip-worktree",
            t if t.chars().all(|c| c.is_ascii_lowercase()) => "assume-unchanged",
            _ => continue,
        };
        flagged.push((file, mode == "120000", blob.to_string(), kind));
    }
    let mut changed = Vec::new();
    let mut files = Vec::new();
    for (file, link, blob, kind) in flagged {
        let Ok(meta) = path.join(&file).symlink_metadata() else { continue };
        match (link, meta.file_type().is_symlink()) {
            // A link's blob is its target; one that can't be read counts as changed.
            (true, true) => {
                let Ok(target) = std::fs::read_link(path.join(&file)) else {
                    changed.push((file, kind));
                    continue;
                };
                if hash_object(repo, path, target.as_os_str().as_bytes())? != blob {
                    changed.push((file, kind));
                }
            }
            // `hash-object` takes paths a line each: one it can't be given counts as changed.
            (false, false) if !file.as_os_str().as_bytes().contains(&b'\n') => {
                files.push((file, blob, kind));
            }
            _ => changed.push((file, kind)),
        }
    }
    if !files.is_empty() {
        // One git for all of them, applying each path's clean filters as `git add` does.
        let mut input = Vec::new();
        for (file, _, _) in &files {
            input.extend_from_slice(file.as_os_str().as_bytes());
            input.push(b'\n');
        }
        let mut hash = git::command_in(repo, path).map_err(|e| git::why(&e))?;
        let o = hashed(hash.args(["hash-object", "--stdin-paths"]), input)?;
        let hashes = String::from_utf8_lossy(&o.stdout);
        let hashes: Vec<&str> = hashes.lines().collect();
        if hashes.len() != files.len() {
            return Err(format!(
                "git hash-object answered for {} of {} files",
                hashes.len(),
                files.len()
            ));
        }
        for ((file, blob, kind), now) in files.into_iter().zip(hashes) {
            if now != blob {
                changed.push((file, kind));
            }
        }
    }
    Ok(Unseen { hidden: changed, nested, unlisted })
}

/// Whether the folder at `path` is empty, but for the OS's folder metadata (`OS_METADATA`), or not
/// there; one that can't be read may hold anything.
fn holds_nothing(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.all(|e| {
            e.is_ok_and(|e| {
                OS_METADATA.iter().any(|name| e.file_name() == *name)
                    && e.file_type().is_ok_and(|t| t.is_file())
            })
        }),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The operation stopped part-way in the worktree at `path` that holds work in the worktree's own
/// git folder, which goes with it: a rebase (its `--autostash` edits are in `rebase-merge` or
/// `rebase-apply`), a `git am` (the patches still to apply) or a merge that stashed edits. No
/// `git status` line or stash shows them. A merge without any, a cherry-pick or a revert keeps
/// no edits there, only which commits it's working through. Err when it can't be told, with why.
fn stopped(repo: &Path, path: &Path) -> Result<Option<&'static str>, String> {
    use std::os::unix::ffi::OsStrExt;
    let o = checked_in(repo, path, &["rev-parse", "--absolute-git-dir"])?;
    let dir = o.stdout.strip_suffix(b"\n").unwrap_or(&o.stdout);
    let dir = Path::new(std::ffi::OsStr::from_bytes(dir));
    for (state, what) in [
        ("rebase-merge", "a rebase in progress"),
        ("rebase-apply", "a rebase or git am in progress"),
    ] {
        match dir.join(state).symlink_metadata() {
            Ok(_) => return Ok(Some(what)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not read the worktree's {state}: {e}")),
        }
    }
    // A ref, so asked of git: a reftable repository has no file for it.
    let args = ["rev-parse", "--verify", "--quiet", "MERGE_AUTOSTASH"];
    match git::run_in(repo, path, &args, GIT_LIMIT) {
        Ok(o) if o.status.success() => Ok(Some("edits stashed by a merge in progress")),
        Ok(o) if o.status.code() == Some(1) => Ok(None),
        Ok(o) => Err(format!("git rev-parse failed: {}", git_error(&o))),
        Err(e) => Err(git::why(&e)),
    }
}

/// The id git gives `content` as a blob, in the repository's own hash.
fn hash_object(repo: &Path, dir: &Path, content: &[u8]) -> Result<String, String> {
    let mut hash = git::command_in(repo, dir).map_err(|e| git::why(&e))?;
    let o = hashed(hash.args(["hash-object", "--stdin"]), content.to_vec())?;
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Runs a `git hash-object` given `input`, as `checked` runs git.
fn hashed(cmd: &mut Command, input: Vec<u8>) -> Result<Output, String> {
    match proc::run_with_input(cmd, input, GIT_LIMIT) {
        Ok(o) if o.status.success() => Ok(o),
        Ok(o) => Err(format!("git hash-object failed: {}", git_error(&o))),
        Err(e) => Err(format!("could not run git: {e}")),
    }
}

/// The ignored files and folders in the worktree at `path`, as `git worktree remove` would delete
/// them, less tagged caches, the OS's folder metadata (`OS_METADATA`) and symlinks: a link holds
/// no content, and git deletes the link, never what it points to, so the notes maintainers link
/// into every worktree don't keep it. A folder holding nothing but ignored files is one `name/`,
/// so a cache reports at its top, where its tag is. Err when git fails, with why.
fn ignored(repo: &Path, path: &Path) -> Result<Vec<String>, String> {
    let args = [
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "--no-empty-directory",
    ];
    let o = checked_in(repo, path, &args)?;
    let list = o
        .stdout
        .split(|&b| b == 0)
        .filter(|e| !e.is_empty())
        .map(|e| String::from_utf8_lossy(e).into_owned())
        .filter(|e| match e.strip_suffix('/') {
            Some(_) => !tagged_cache(&path.join(e)),
            // git lists a link without a slash, even one to a folder; `symlink_metadata` sees
            // the link itself, not what it points to.
            None => {
                !OS_METADATA.contains(&e.rsplit('/').next().unwrap_or(e))
                    && !path.join(e).symlink_metadata().is_ok_and(|m| m.file_type().is_symlink())
            }
        })
        .collect();
    Ok(list)
}

/// Files the OS writes into folders you open (Finder's, Explorer's), which never hold work. A
/// global gitignore usually ignores them, so without this exception nearly every worktree opened
/// on macOS would stay. Files only, by exact name in any folder: a folder git reports whole still
/// counts, and this is no list of build folders (`node_modules/`, `.venv/` and `.idea/` count).
const OS_METADATA: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

/// The Cache Directory Tagging spec's signature, which a cache's `CACHEDIR.TAG` starts with.
const CACHEDIR_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// Whether `dir` is a cache its tool rebuilds, tagged as the spec says (Cargo's `target/`,
/// pytest's, mypy's and ruff's caches): deleting it loses nothing. The signature, not just the
/// file's name, so a stray `CACHEDIR.TAG` doesn't make a folder of real work deletable. No list of
/// names like `node_modules`: what isn't tagged counts as work.
fn tagged_cache(dir: &Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    let mut head = [0; CACHEDIR_SIGNATURE.len()];
    // The tag itself, a regular file as the spec has it: never what a link in its place leads
    // to, and opened without waiting, as a named pipe there would hold the check up for good.
    let mut tag = std::fs::OpenOptions::new();
    tag.read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    tag.open(dir.join("CACHEDIR.TAG"))
        .and_then(|mut f| {
            if !f.metadata()?.is_file() {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            f.read_exact(&mut head)
        })
        .is_ok_and(|()| head == CACHEDIR_SIGNATURE)
}

/// Removes a worktree `removal_check` found safe, and its merged branch. `check.ignored` are the
/// ignored files the user chose to delete with it, empty unless they did (`safe_but_ignored`). It
/// checks again first, as the session may have committed or written files while the dialog was
/// open, and keeps everything if anything changed, including ignored files that weren't there. git
/// refuses a worktree with changes, and the branch goes only while it still points at the commit
/// the check verified, so nothing is forced. Err says why nothing was removed. The git that
/// deletes the folder shares `hold`, the ticket's owner lock, which the caller must have taken:
/// it keeps the ticket from coming back into the folder, and if taskman ends meanwhile, until git
/// is done.
pub fn remove(
    repo: &Path,
    check: &RemoveCheck,
    merged: Option<&str>,
    hold: &Hold,
) -> Result<String, String> {
    let place = untrusted::path(&check.path);
    let mut now = removal_check(repo, &check.path, merged)?
        .ok_or_else(|| format!("{place} isn't a worktree any more"))?;
    if let Some(ours) = &check.keeps_branch {
        now = now.keeping_branch(ours);
    }
    if !now.problems.is_empty() {
        return Err(format!("it has {} now", now.problems.join(", ")));
    }
    let new: Vec<String> = now.ignored.into_iter().filter(|f| !check.ignored.contains(f)).collect();
    if !new.is_empty() {
        return Err(format!("it has new ignored files: {}", some_of(&new)));
    }
    // A branch `for_ticket` left out is never deleted, so only one it kept has to be the same.
    if now.head != check.head || check.branch.is_some() && now.branch != check.branch {
        return Err("its branch moved after the check".into());
    }
    crate::clone::clear_of(&check.path)?;
    let f = check.path.to_string_lossy();
    // git's own refusal runs `git status` with the repository's settings, so it's told to look for
    // untracked files too (see `STATUS`); the check above already did, this is the last guard.
    let mut cmd = git::command(repo).map_err(|e| git::why(&e))?;
    cmd.args(["-c", "status.showUntrackedFiles=normal", "worktree", "remove", &f]);
    hold.share(&mut cmd);
    match changing(&mut cmd) {
        Ok(o) if o.status.success() => {}
        Ok(o) => return Err(git_error(&o)),
        Err(e) => return Err(git::why(&e)),
    }
    let Some(b) = &check.branch else {
        return Ok(match &check.kept_branch {
            Some(note) => format!("Removed {place}; {note}"),
            None => format!("Removed {place}"),
        });
    };
    match delete_branch(repo, b, &check.head) {
        Ok(()) => Ok(format!("Removed {place} and branch {b}")),
        Err(e) => Ok(format!("Removed {place}; kept branch {b}: {e}")),
    }
}

/// Deletes branch `b` only if it still points at `head`, in one step: a commit made after the
/// check moves it, and then it stays. Not `branch -d`: a squash-merged branch isn't an ancestor of
/// anything, but the check found its work merged. Some branches stay whatever the check said,
/// each with why: the default branch and the one the repository's HEAD names, which a session
/// may have checked out in its worktree; a link to another branch, made by hand and so not
/// taskman's to remove; and one checked out in another folder, which `branch -D` would refuse
/// too.
fn delete_branch(repo: &Path, b: &str, head: &str) -> Result<(), String> {
    let r = format!("refs/heads/{b}");
    // Names compare ignoring case, as a case-insensitive disk (macOS's, by default) holds
    // `refs/heads/MAIN` and `refs/heads/main` in one file.
    let same = |a: &str| a.eq_ignore_ascii_case(b);
    match local_default_branch(repo) {
        Some(d) if d.strip_prefix("refs/remotes/origin/").is_some_and(same) => {
            return Err("it's the default branch".into());
        }
        // Without `origin/HEAD` (no remote, or one added by hand) the usual names stand in.
        None if ["main", "master"].into_iter().any(same) => {
            return Err("it's named like a default branch".into());
        }
        _ => {}
    }
    // A bare repository's too, which no worktree lists as checked out.
    if checkout_branch(repo).is_some_and(|h| h.strip_prefix("refs/heads/").is_some_and(same)) {
        return Err("it's the branch the repository's HEAD names".into());
    }
    // `--quiet` answers 0 for a link only, with the branch it leads to in the end.
    match git(repo, &["symbolic-ref", "--quiet", &r]) {
        Ok(o) if o.status.success() => {
            let to = String::from_utf8_lossy(&o.stdout);
            return Err(format!("it's a link to {}", short_branch(to.trim())));
        }
        // 1 is "not a link", which a missing branch is too: the delete below then fails.
        Ok(o) if o.status.code() == Some(1) => {}
        Ok(o) => return Err(git_error(&o)),
        Err(e) => return Err(e.to_string()),
    }
    let list = git(repo, &["worktree", "list", "--porcelain"]).map_err(|e| e.to_string())?;
    if !list.status.success() {
        return Err(git_error(&list));
    }
    let list = github::parse_worktrees(&String::from_utf8_lossy(&list.stdout));
    if let Some(w) = list.iter().find(|w| w.branch.as_deref().is_some_and(same)) {
        return Err(format!("it's checked out in {}", untrusted::path(&w.path)));
    }
    // `--no-deref`: should it have become a link since the look above, only the link goes.
    match git(repo, &["update-ref", "--no-deref", "-d", &r, head]) {
        Ok(o) if o.status.success() => {}
        Ok(_) if rev(repo, &r).is_some_and(|now| now != head) => {
            return Err("it has new commits".into());
        }
        Ok(o) => return Err(git_error(&o)),
        Err(e) => return Err(e.to_string()),
    }
    // What `branch -D` also drops: its upstream and other settings.
    let _ = git(repo, &["config", "--remove-section", &format!("branch.{b}")]);
    Ok(())
}

/// Whether two paths are the same folder. git lists worktrees by their real paths, which differ
/// from the ones taskman keeps behind a symlink (macOS's /var, a linked home or projects folder).
pub fn same_path(a: &Path, b: &Path) -> bool {
    a == b
        || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
        // One that's gone can't be resolved, but its folder can: git lists a worktree removed by
        // hand by its real path.
        || a.file_name().is_some()
            && a.file_name() == b.file_name()
            && matches!((a.parent(), b.parent()), (Some(x), Some(y)) if same_path(x, y))
}

/// The commit `rev` names, as a full id.
fn rev(dir: &Path, rev: &str) -> Option<String> {
    let o =
        git(dir, &["rev-parse", "--verify", "--quiet", rev]).ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The default branch's name, like `main`, as git last saw `origin/HEAD`; `main` when unknown.
/// Quick: no network.
pub fn default_branch_name(repo: &Path) -> String {
    default_branch_of(repo).name
}

/// The branch a ticket's worktree starts from when it stacks on no other (see `create`).
#[derive(Clone, Debug, PartialEq)]
pub struct DefaultBranch {
    /// Its name, like `main`: origin's default as git last saw `origin/HEAD`, else `main`, or
    /// without a remote the main checkout's own branch. `main` too where git can't tell.
    pub name: String,
    /// Where a new worktree starts, for the Add form to say: `origin/main`, or the local HEAD.
    pub start: String,
}

/// As `DefaultBranch` says. Quick: no network.
pub fn default_branch_of(repo: &Path) -> DefaultBranch {
    if let Some(b) = local_default_branch(repo) {
        let name = b.strip_prefix("refs/remotes/origin/").unwrap_or(&b).to_string();
        let start = b.strip_prefix("refs/remotes/").unwrap_or(&b).to_string();
        return DefaultBranch { name, start };
    }
    let unknown = || DefaultBranch { name: "main".into(), start: "origin/main".into() };
    if !ok(&git(repo, &["rev-parse", "--git-dir"])) {
        return unknown();
    }
    if ok(&git(repo, &["remote", "get-url", "origin"])) {
        // `create` asks the remote, which the form can't wait for.
        return DefaultBranch { start: "origin's default branch".into(), ..unknown() };
    }
    match checkout_branch(repo).as_deref().map(short_branch) {
        Some(b) => DefaultBranch { start: format!("HEAD ({b}): no remote"), name: b.to_string() },
        None => DefaultBranch { start: "HEAD: no remote".into(), ..unknown() },
    }
}

/// `origin/HEAD` as git last saw it, as its ref, like `refs/remotes/origin/main`, without asking
/// the remote. Not `--short`, which says `remotes/origin/main` when a local branch is named
/// `origin/main` too, and as `origin/main` git would take that branch instead.
fn local_default_branch(repo: &Path) -> Option<String> {
    let o = git(repo, &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"])
        .ok()
        .filter(|o| o.status.success())?;
    let b = String::from_utf8_lossy(&o.stdout).trim().to_string();
    b.starts_with("refs/remotes/origin/").then_some(b)
}

/// The branch the main checkout at `repo` is on, as its ref, like `refs/heads/main`. None when its
/// HEAD is detached. Not `--short`, which says `heads/main` when a tag is named `main` too.
fn checkout_branch(repo: &Path) -> Option<String> {
    git(repo, &["symbolic-ref", "--quiet", "HEAD"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|b| b.starts_with("refs/heads/"))
}

/// A branch's name from its ref: `main` from `refs/heads/main`.
fn short_branch(r: &str) -> &str {
    r.strip_prefix("refs/heads/").unwrap_or(r)
}

/// Origin's default branch, as its ref, like `refs/remotes/origin/main`: from `origin/HEAD`, or by
/// asking the remote when a remote added by hand never set it.
fn default_branch(repo: &Path) -> Option<String> {
    if let Some(b) = local_default_branch(repo) {
        return Some(b);
    }
    let o = git::run(repo, &["ls-remote", "--symref", "origin", "HEAD"], FETCH_LIMIT)
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&o.stdout);
    let head =
        text.lines().find_map(|l| l.strip_prefix("ref: refs/heads/")?.split_whitespace().next())?;
    let b = format!("refs/remotes/origin/{head}");
    ok(&git(repo, &["rev-parse", "--verify", "--quiet", &b])).then_some(b)
}

/// A worktree inside the main checkout would show up there as untracked: ignore its folder in
/// `.git/info/exclude`, which stays local, rather than touching `.gitignore`.
fn exclude_if_inside(repo: &Path, folder: &Path) {
    let Ok(rel) = folder.strip_prefix(repo) else { return };
    let dir = rel.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(rel);
    let line = format!("/{}/", dir.display());
    let Some(common) = git(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .ok()
        .filter(|o| o.status.success())
    else {
        return;
    };
    let path = PathBuf::from(String::from_utf8_lossy(&common.stdout).trim()).join("info/exclude");
    // Bytes, as the file needn't be UTF-8, and appended to: a read that failed must never empty
    // the user's own rules.
    let text = match std::fs::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return,
    };
    if text.split(|&b| b == b'\n').any(|l| l.trim_ascii() == line.as_bytes()) {
        return;
    }
    let sep = if text.is_empty() || text.ends_with(b"\n") { "" } else { "\n" };
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")));
    let file = std::fs::OpenOptions::new().append(true).create(true).open(&path);
    if let Ok(mut file) = file {
        let _ = file.write_all(format!("{sep}# taskman worktrees\n{line}\n").as_bytes());
    }
}

/// The session waits on the network calls, so an unreachable remote gives up after a while
/// rather than holding it for minutes.
const FETCH_LIMIT: Duration = Duration::from_secs(30);
/// Long enough for a big checkout and the hooks it runs; it only stops a git that hangs.
const GIT_LIMIT: Duration = Duration::from_secs(300);

/// A repository's last fetch by `fetch`: when it began, and its result.
type LastFetch = Option<(Instant, Result<(), String>)>;
/// Each repository's, locked while one runs.
static FETCHES: Mutex<BTreeMap<PathBuf, Arc<Mutex<LastFetch>>>> = Mutex::new(BTreeMap::new());

/// Fetches origin, or says why it couldn't and what to do about it. One at a time in a repository,
/// as two at once fail on each other's lock of a ref that moved; those that waited share the next
/// one, so an origin that doesn't answer isn't waited for once a ticket.
fn fetch(repo: &Path) -> Result<(), String> {
    let asked = Instant::now();
    let last = {
        let mut all = FETCHES.lock().unwrap_or_else(PoisonError::into_inner);
        all.entry(repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf())).or_default().clone()
    };
    let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((began, res)) = &*last
        && *began >= asked
    {
        return res.clone();
    }
    let began = Instant::now();
    // Once more when another git had the lock: a session's own fetch, which nothing here holds up.
    let res = match fetch_once(repo) {
        Err(e) if e.locked => fetch_once(repo),
        res => res,
    };
    let res = res.map_err(|e| e.why);
    *last = Some((began, res.clone()));
    res
}

/// Why `fetch_once` failed.
struct FetchFailed {
    why: String,
    /// Another git was writing the same ref.
    locked: bool,
}

fn fetch_once(repo: &Path) -> Result<(), FetchFailed> {
    let failed = |why| FetchFailed { why, locked: false };
    // In English, which `fetch_error` reads. The repository's own branches only: fetching a
    // submodule runs git in its folder under `.git/modules`, with that folder's own configuration,
    // which a session can write (see `STATUS`).
    let mut fetch = git::command(repo).map_err(|e| failed(git::why(&e)))?;
    fetch.args(["fetch", "--quiet", "--no-recurse-submodules", "origin"]).env("LC_ALL", "C");
    match proc::run(&mut fetch, FETCH_LIMIT) {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr);
            Err(FetchFailed { why: fetch_error(&err), locked: err.contains("cannot lock ref") })
        }
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            Err(failed(format!("origin didn't answer within {}s", FETCH_LIMIT.as_secs())))
        }
        Err(e) => Err(failed(format!("could not run git: {e}"))),
    }
}

/// Why a fetch failed, from git's stderr. git runs without a terminal (`proc::run`), so ssh can't
/// ask for a key's passphrase or about a new host, nor git for a login: those are what to fix.
fn fetch_error(stderr: &str) -> String {
    if stderr.contains("Enter passphrase") {
        "your ssh key has a passphrase; add it to ssh-agent with ssh-add".into()
    } else if stderr.contains("Permission denied (publickey") {
        "ssh refused your key; one with a passphrase must be in ssh-agent (ssh-add)".into()
    } else if stderr.contains("Host key verification failed") {
        "ssh doesn't know origin's host yet; run git fetch in a terminal once to accept it".into()
    } else if stderr.contains("terminal prompts disabled") {
        "git needs a login for origin; set up a credential helper (for GitHub, gh auth setup-git)"
            .into()
    } else {
        // The first `fatal:`, as git follows a failure to reach the remote with advice.
        let mut lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
        let line = lines.clone().find(|l| l.starts_with("fatal: ")).or_else(|| lines.next_back());
        let line = line.unwrap_or("git fetch failed");
        line.strip_prefix("fatal: ").unwrap_or(line).to_string()
    }
}

fn git(repo: &Path, args: &[&str]) -> std::io::Result<Output> {
    git::run(repo, args, GIT_LIMIT)
}

/// A git that adds or removes a worktree, left to finish if taskman quits meanwhile
/// (`proc::run_past_quit`).
fn changing(cmd: &mut Command) -> std::io::Result<Output> {
    proc::run_past_quit(cmd, GIT_LIMIT)
}

fn ok(out: &std::io::Result<Output>) -> bool {
    out.as_ref().is_ok_and(|o| o.status.success())
}

/// git's own complaint, without its `fatal:` prefix.
fn git_error(o: &Output) -> String {
    let err = String::from_utf8_lossy(&o.stderr);
    let line = err
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("git worktree add failed")
        .trim();
    line.strip_prefix("fatal: ")
        .or_else(|| line.strip_prefix("error: "))
        .unwrap_or(line)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::cell::Cell;
    use std::os::unix::process::CommandExt;

    #[test]
    fn names_branches_per_tracker() {
        let linear = Some(Provider::Linear);
        let jira = Some(Provider::Jira);
        assert_eq!(
            branch_name(TRACKER, linear, "ENG-52", "Fix login", "you/eng-52-fix-login"),
            "you/eng-52-fix-login"
        );
        // A Local files ticket's branch is made from its file's name (`local::File::branch`).
        assert_eq!(
            branch_name(TRACKER, Some(Provider::Local), "WP-3", "Fix login", "WP-3-fix-login"),
            "WP-3-fix-login"
        );
        assert_eq!(
            branch_name(TRACKER, jira, "eng-52", "Fix the login page", ""),
            "ENG-52-fix-the-login-page"
        );
        // A tracker's name with characters a brief can't carry gives way to the key and title.
        assert_eq!(
            branch_name(TRACKER, linear, "ENG-52", "Fix login", "you/eng-52 $(x)\u{E0041}"),
            "ENG-52-fix-login"
        );
        // The issue couldn't be fetched: just the key.
        assert_eq!(branch_name(TRACKER, linear, "ENG-52", "", ""), "ENG-52");
        assert_eq!(branch_name(TRACKER, None, "ENG-52", "", ""), "ENG-52");
        assert_eq!(
            branch_name(
                "feature/{KEY}-{slug}",
                linear,
                "ENG-52",
                "Fix login",
                "you/eng-52-fix-login"
            ),
            "feature/ENG-52-fix-login"
        );
        assert_eq!(branch_name("{key}", jira, "ENG-52", "Fix login", ""), "eng-52");
    }

    #[test]
    fn slugs_titles() {
        assert_eq!(
            slug("Create a worktree, with the tracker's branch name"),
            "create-a-worktree-with-the-trackers-branch-name"
        );
        assert_eq!(slug("  Fix: login (SSO)  "), "fix-login-sso");
        let long =
            slug("Create a worktree for each ticket with the tracker's branch name and more words");
        assert!(long.len() <= 50 && !long.ends_with('-'), "{long}");
        assert_eq!(long, "create-a-worktree-for-each-ticket-with-the");
    }

    #[test]
    fn places_folders() {
        let repo = Path::new("/src/acme-web");
        assert_eq!(folder_path(BESIDE, repo, "eng-52"), Path::new("/src/acme-web-ENG-52"));
        assert_eq!(
            folder_path(INSIDE, repo, "ENG-52"),
            Path::new("/src/acme-web/.claude/worktrees/ENG-52")
        );
    }

    /// A clone of a bare `origin` whose main moves on after the clone, so a worktree from the
    /// latest main has a commit the local checkout doesn't.
    fn scratch_repo(name: &str) -> (PathBuf, PathBuf) {
        let root = crate::store::scratch::dir().join("wt").join(name);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // git reports worktrees by their real path, and macOS's temp folder is behind a symlink
        // (/var -> /private/var).
        let root = std::fs::canonicalize(&root).unwrap();
        let sh = |dir: &Path, cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        sh(
            &root,
            "git init -q --bare -b main origin.git && git clone -q origin.git acme-web 2>/dev/null",
        );
        let repo = root.join("acme-web");
        sh(
            &repo,
            &format!(
                "git {id} commit -q --allow-empty -m one && git push -q origin main && git branch eng-7-old && git push -q origin eng-7-old:eng-8-remote && git remote set-head origin main >/dev/null"
            ),
        );
        sh(
            &root,
            &format!(
                "git clone -q origin.git other && cd other && git {id} commit -q --allow-empty -m two && git push -q origin main"
            ),
        );
        (root, repo)
    }

    /// Out of a clone, a branch is taskman's only where the clone's `set` ref says taskman last put
    /// it: one the user moved meanwhile stays theirs, so no later clone's imports move it.
    #[test]
    fn a_branch_moved_since_taskman_set_it_is_the_users() {
        let (_, repo) = scratch_repo("still-ours");
        let set = "refs/taskman/0123/set";
        let run = |args: &[&str]| assert!(ok(&git(&repo, args)), "{args:?}");
        // No such ref: what was known before stands.
        assert!(still_ours(&repo, "eng-7-old", Some(set), true));
        assert!(!still_ours(&repo, "eng-7-old", Some(set), false));
        assert!(still_ours(&repo, "eng-7-old", None, true));
        run(&["update-ref", set, "eng-7-old"]);
        assert!(still_ours(&repo, "eng-7-old", Some(set), false));
        let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        run(&[&id[..], &["commit", "-q", "--allow-empty", "-m", "mine"]].concat());
        run(&["branch", "-f", "eng-7-old", "HEAD"]);
        assert!(!still_ours(&repo, "eng-7-old", Some(set), true));
        // Nor one that's gone.
        run(&["branch", "-D", "eng-7-old"]);
        assert!(!still_ours(&repo, "eng-7-old", Some(set), true));
    }

    /// A clone's branch starts where a worktree's would: a local branch at its tip, origin's
    /// branch at its tip, and a new one at origin's default after the fetch (here ahead of the
    /// local main), or at a base it stacks on; a base that's gone says so.
    #[test]
    fn a_clones_branch_starts_where_a_worktrees_would() {
        let (root, repo) = scratch_repo("starting");
        let at = |r: &str| rev(&repo, &format!("{r}^{{commit}}")).unwrap();
        let start = |b: &str, base: Option<&str>| starting_commit(&repo, b, base).unwrap();
        let s = start("eng-7-old", None);
        assert_eq!((s.commit, s.stacked), (at("eng-7-old"), false));
        let s = start("eng-8-remote", None);
        assert_eq!((s.commit, s.track), (at("refs/remotes/origin/eng-8-remote"), true));
        assert!(!start("eng-7-old", None).track);
        let s = start("eng-52", None);
        assert_eq!(s.commit, at("refs/remotes/origin/main"));
        assert_ne!(s.commit, at("main"), "not fetched first");
        let s = start("eng-53", Some("eng-7-old"));
        assert_eq!((s.commit, s.stacked), (at("eng-7-old"), true));
        let s = start("eng-54", Some("eng-1-gone"));
        assert!(!s.stacked && s.note.unwrap().contains("eng-1-gone is gone"));
        assert!(starting_commit(&repo, "bad..name", None).unwrap_err().contains("valid branch"));
        let _ = std::fs::remove_dir_all(root);
    }

    thread_local! {
        /// The time limit of a `git worktree add` this thread runs, in place of `GIT_LIMIT`.
        pub(super) static ADD_LIMIT: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    /// Commits a file to a new branch `eng-52-slow` whose checkout, while `<root>/slow` exists,
    /// runs `first` in the worktree, writes its process group to `<root>/pgid` and waits, as a big
    /// or Git LFS checkout might.
    fn slow_branch(root: &Path, repo: &Path, first: &str) {
        let r = root.display();
        let smudge = format!(
            "if [ -e '{r}/slow' ]; then {first}; ps -o pgid= -p $$ > '{r}/pgid.new' && \
             mv '{r}/pgid.new' '{r}/pgid'; sleep 30; fi; cat"
        );
        let id = "-c user.name=t -c user.email=t@example.com";
        let script = format!(
            "git checkout -q -b eng-52-slow && echo '* filter=slow' > .gitattributes && \
             echo hello > a.txt && git add . && git {id} commit -q -m slow && git checkout -q main"
        );
        let o = Command::new("sh").arg("-c").arg(script).current_dir(repo).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert!(ok(&git(repo, &["config", "filter.slow.smudge", &smudge])));
        std::fs::write(root.join("slow"), "").unwrap();
    }

    /// Runs `create` on the slow branch until its checkout is stopped at the time limit, and
    /// returns the error: with a longer limit each time a slow machine hadn't started it by then.
    fn stopped_at_the_limit(root: &Path, repo: &Path, folder: &Path) -> String {
        for secs in [2, 4, 8, 16] {
            ADD_LIMIT.set(Some(Duration::from_secs(secs)));
            let e = create(repo, folder, "eng-52-slow", None, false).unwrap_err();
            if root.join("pgid").exists() {
                return e;
            }
        }
        panic!("the checkout never started");
    }

    /// Waits for the slow checkout to start, then stops its whole process group in the order the
    /// time limit does: git first. macOS signals a group one process at a time, the newest first,
    /// so the group alone could have git see its checkout end and be killed undoing the worktree.
    fn stop_slow_checkout(root: &Path) {
        let pgid = root.join("pgid");
        let start = std::time::Instant::now();
        while !pgid.exists() {
            assert!(start.elapsed() < Duration::from_secs(30), "the checkout never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let pgid = std::fs::read_to_string(&pgid).unwrap();
        for who in [pgid.trim().to_string(), format!("-{}", pgid.trim())] {
            let o = Command::new("kill").args(["-KILL", "--", &who]).output().unwrap();
            // git may have been reaped by the second, and with it the last of its group.
            assert!(o.status.success() || who.starts_with('-'), "{o:?}");
        }
        std::fs::remove_file(root.join("pgid")).unwrap();
    }

    /// The owner lock removal must hold, on a made-up ticket's file in the scratch folder.
    fn hold(root: &Path) -> Hold {
        crate::resume::take(&root.join("ENG.owner")).unwrap().unwrap()
    }

    #[test]
    fn never_leaves_or_adopts_a_half_made_worktree() {
        let (root, repo) = scratch_repo("stopped");
        slow_branch(&root, &repo, ":");
        let folder = folder_path(BESIDE, &repo, "ENG-52");
        let listed = || {
            let list = github::worktrees(&repo).unwrap();
            list.into_iter().find(|w| same_path(&w.path, &folder))
        };

        // Its own `git worktree add` stopped mid-checkout: it says so and takes the folder away.
        let creating = {
            let (repo, folder) = (repo.clone(), folder.clone());
            std::thread::spawn(move || create(&repo, &folder, "eng-52-slow", None, false))
        };
        stop_slow_checkout(&root);
        let e = creating.join().unwrap().unwrap_err();
        assert!(!folder.exists(), "{e}; git lists {:?}", listed());
        assert_eq!(listed(), None);

        // One stopped before taskman last quit, say, locked and with every file staged for
        // deletion: made again, not adopted.
        let mut add = Command::new("git");
        add.arg("-C").arg(&repo).args(["worktree", "add"]).arg(&folder).arg("eng-52-slow");
        let mut adding = add
            .env("LC_ALL", "C")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        stop_slow_checkout(&root);
        let _ = adding.wait();
        assert!(listed().is_some_and(|w| w.unfinished()));
        assert_eq!(github::find_worktree(&repo, "ENG-52", &[]), None);
        std::fs::remove_file(root.join("slow")).unwrap();
        let c = create(&repo, &folder, "eng-52-slow", None, false).unwrap();
        assert!(c.made);
        assert_eq!(std::fs::read_to_string(folder.join("a.txt")).unwrap(), "hello\n");
        let status = git(&folder, &["status", "--porcelain"]).unwrap();
        assert_eq!(String::from_utf8_lossy(&status.stdout), "");
        assert_eq!(listed().and_then(|w| w.locked), None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A checkout stopped at the time limit leaves nothing, though its folder takes longer to
    /// delete than git is given to end: git asked to end would be killed part-way through deleting
    /// it, with the worktree already off its list.
    #[test]
    fn a_checkout_stopped_at_the_limit_leaves_no_folder() {
        let (root, repo) = scratch_repo("limit");
        slow_branch(&root, &repo, "mkdir -p many && (cd many && seq 20000 | xargs touch)");
        let folder = folder_path(BESIDE, &repo, "ENG-52");
        proc::set_stop_grace(Duration::from_millis(20));
        let e = stopped_at_the_limit(&root, &repo, &folder);
        assert!(!folder.exists(), "{e}; git lists {:?}", github::worktrees(&repo));
        assert!(!e.contains("still there"), "{e}");
        assert!(!github::worktrees(&repo).unwrap().iter().any(|w| w.path == folder));
        std::fs::remove_file(root.join("slow")).unwrap();
        ADD_LIMIT.set(None);
        assert!(create(&repo, &folder, "eng-52-slow", None, false).unwrap().made);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A half-made worktree's folder that can't be deleted is named, with what to do, and stays.
    #[test]
    fn says_what_is_left_of_a_half_made_worktree() {
        // SAFETY: geteuid only returns this process's effective user id.
        if unsafe { libc::geteuid() } == 0 {
            return; // root deletes from a read-only folder too
        }
        let (root, repo) = scratch_repo("stuck");
        slow_branch(&root, &repo, "mkdir -p stuck && touch stuck/file && chmod 500 stuck");
        let folder = folder_path(BESIDE, &repo, "ENG-52");
        let e = stopped_at_the_limit(&root, &repo, &folder);
        let left = folder.join("stuck");
        assert!(left.join("file").exists());
        assert!(e.contains(&format!("{} is still there", untrusted::path(&folder))), "{e}");
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(&left, mode).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    /// A link where the worktree would go isn't followed to a half-made one elsewhere, which may
    /// be another ticket's, still being made.
    #[test]
    fn removes_no_half_made_worktree_through_a_link() {
        let (root, repo) = scratch_repo("half-made-link");
        let real = root.join("elsewhere");
        let r = real.to_string_lossy();
        assert!(ok(&git(&repo, &["worktree", "add", "-q", "-b", "eng-9", &r])));
        assert!(ok(&git(&repo, &["worktree", "lock", "--reason", "initializing", &r])));
        let folder = folder_path(BESIDE, &repo, "ENG-52");
        std::os::unix::fs::symlink(&real, &folder).unwrap();
        let e = create(&repo, &folder, "eng-52", None, false).unwrap_err();
        assert!(e.contains("is a link"), "{e}");
        assert!(real.join(".git").exists() && folder.is_symlink());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn adds_to_an_exclude_file_that_isnt_utf8() {
        let (root, repo) = scratch_repo("exclude");
        let path = repo.join(".git/info/exclude");
        let theirs = b"/secrets/\n# caf\xe9\n/build".to_vec();
        std::fs::write(&path, &theirs).unwrap();
        create(&repo, &folder_path(INSIDE, &repo, "ENG-53"), "ENG-53", None, false).unwrap();
        let mut want = theirs;
        want.extend_from_slice(b"\n# taskman worktrees\n/.claude/worktrees/\n");
        assert_eq!(std::fs::read(&path).unwrap(), want);
        create(&repo, &folder_path(INSIDE, &repo, "ENG-54"), "ENG-54", None, false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), want);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Origin's default as git last saw it; without a remote, the branch the main checkout is on,
    /// which is where `create` starts a worktree then.
    #[test]
    fn names_where_a_new_worktree_starts() {
        let (root, repo) = scratch_repo("default");
        let main = DefaultBranch { name: "main".into(), start: "origin/main".into() };
        assert_eq!(default_branch_of(&repo), main);
        let o = Command::new("sh")
            .arg("-c")
            .arg("git init -q -b master local && git -C local remote add upstream ../origin.git")
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let local =
            DefaultBranch { name: "master".into(), start: "HEAD (master): no remote".into() };
        assert_eq!(default_branch_of(&root.join("local")), local);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A local branch named `origin/main` makes `symbolic-ref --short` say `remotes/origin/main`,
    /// and `origin/main` ambiguous: the default branch, a new worktree's start (also when
    /// `origin/HEAD` was never set and the remote is asked) and the removal check still go by
    /// origin's, and a branch only origin has is still checked out from origin's.
    #[test]
    fn a_local_branch_named_like_origins_changes_nothing() {
        let (root, repo) = scratch_repo("shadowed");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        // The local branch is a commit ahead of origin's, which nobody pushed.
        sh(
            &repo,
            &format!(
                "git {id} commit -q --allow-empty -m ahead && git branch origin/main && \
                 git branch origin/eng-8-remote && git reset -q --hard HEAD~1"
            ),
        );
        let main = DefaultBranch { name: "main".into(), start: "origin/main".into() };
        assert_eq!(default_branch_of(&repo), main);
        assert_eq!(local_default_branch(&repo).as_deref(), Some("refs/remotes/origin/main"));
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-1"), "ENG-1", None, false).unwrap().path;
        let head = |dir: &Path, r: &str| {
            String::from_utf8_lossy(&git(dir, &["rev-parse", r]).unwrap().stdout).to_string()
        };
        assert_eq!(head(&wt, "HEAD"), head(&repo, "refs/remotes/origin/main"));
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("ENG-1")));
        assert!(remove(&repo, &check, None, &lock).unwrap().starts_with("Removed"));
        // From git 2.48 a fetch sets `origin/HEAD` again unless told not to; older git ignores
        // the setting.
        sh(
            &repo,
            "git config remote.origin.followRemoteHEAD never && git remote set-head origin -d",
        );
        let asked =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-2"), "ENG-2", None, false).unwrap().path;
        assert_eq!(head(&asked, "HEAD"), head(&repo, "refs/remotes/origin/main"));
        assert!(local_default_branch(&repo).is_none(), "the remote was asked");
        let tracking =
            create(&repo, &folder_path(BESIDE, &repo, "eng-8"), "eng-8-remote", None, false)
                .unwrap()
                .path;
        assert_eq!(head(&tracking, "HEAD"), head(&repo, "refs/remotes/origin/eng-8-remote"));
        let config = |key: &str| {
            String::from_utf8_lossy(&git(&repo, &["config", key]).unwrap().stdout)
                .trim()
                .to_string()
        };
        assert_eq!(config("branch.eng-8-remote.remote"), "origin");
        assert_eq!(config("branch.eng-8-remote.merge"), "refs/heads/eng-8-remote");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn creates_worktrees() {
        let (root, repo) = scratch_repo("create");
        let head = |dir: &Path, rev: &str| {
            String::from_utf8(git(dir, &["rev-parse", rev]).unwrap().stdout).unwrap()
        };

        // A new branch starts from the fetched main, not the stale local one.
        let folder = folder_path(BESIDE, &repo, "ENG-52");
        let c = create(&repo, &folder, "ENG-52-fix-login", None, false).unwrap();
        assert_eq!((c.path.as_path(), c.note, c.made), (folder.as_path(), None, true));
        assert_eq!(head(&folder, "HEAD"), head(&repo, "origin/main"));
        assert_ne!(head(&folder, "HEAD"), head(&repo, "main"));

        // An existing branch, local or only on origin, is checked out rather than created.
        assert!(
            create(&repo, &folder_path(BESIDE, &repo, "ENG-7"), "eng-7-old", None, false).is_ok()
        );
        let remote = folder_path(BESIDE, &repo, "ENG-8");
        create(&repo, &remote, "eng-8-remote", None, false).unwrap();
        assert_eq!(head(&remote, "HEAD"), head(&repo, "origin/eng-8-remote"));

        // Its own folder again is fine, though git didn't make it now: made only when taskman
        // started making it there before. Someone else's folder isn't touched.
        assert!(!create(&repo, &folder, "ENG-52-fix-login", None, false).unwrap().made);
        assert!(create(&repo, &folder, "ENG-52-fix-login", None, true).unwrap().made);
        // Found by its real path when it's named through a symlink, as on macOS.
        let linked = root.with_extension("link");
        let _ = std::fs::remove_file(&linked);
        std::os::unix::fs::symlink(&root, &linked).unwrap();
        let via_link = linked.join(folder.file_name().unwrap());
        assert!(!create(&repo, &via_link, "ENG-52-fix-login", None, false).unwrap().made);
        assert!(create(&repo, &via_link, "ENG-52-fix-login", None, true).unwrap().made);
        std::fs::remove_file(&linked).unwrap();
        std::fs::create_dir_all(root.join("acme-web-ENG-9")).unwrap();
        assert!(
            create(&repo, &folder_path(BESIDE, &repo, "ENG-9"), "ENG-9", None, false)
                .unwrap_err()
                .contains("already exists")
        );
        assert!(
            create(&repo, &folder_path(BESIDE, &repo, "ENG-10"), "bad..name", None, false)
                .unwrap_err()
                .contains("valid branch")
        );

        // Inside the checkout, the folder is ignored locally so it doesn't show as untracked.
        create(&repo, &folder_path(INSIDE, &repo, "ENG-53"), "ENG-53", None, false).unwrap();
        let status =
            String::from_utf8(git(&repo, &["status", "--porcelain"]).unwrap().stdout).unwrap();
        assert_eq!(status, "");
        let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.matches("/.claude/worktrees/").count(), 1);
        create(&repo, &folder_path(INSIDE, &repo, "ENG-54"), "ENG-54", None, false).unwrap();
        assert_eq!(std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap(), exclude);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn makes_a_worktree_removed_by_hand_again() {
        let (root, repo) = scratch_repo("again");
        let head = |dir: &Path| String::from_utf8(git(dir, &["rev-parse", "HEAD"]).unwrap().stdout);
        let folder = folder_path(BESIDE, &repo, "ENG-52");
        create(&repo, &folder, "ENG-52-fix-login", None, false).unwrap();
        let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        assert!(ok(&git(
            &folder,
            &[&id[..], &["commit", "-q", "--allow-empty", "-m", "work"]].concat()
        )));
        let work = head(&folder).unwrap();
        // git still lists it, and would add none in its place.
        std::fs::remove_dir_all(&folder).unwrap();
        let c = create(&repo, &folder, "ENG-52-fix-login", None, false).unwrap();
        assert!(c.made);
        assert_eq!(head(&folder).unwrap(), work, "made again on its branch, with its commits");

        // A locked one is the user's to let go of.
        assert!(ok(&git(&repo, &["worktree", "lock", &folder.to_string_lossy()])));
        std::fs::remove_dir_all(&folder).unwrap();
        let e = create(&repo, &folder, "ENG-52-fix-login", None, false).unwrap_err();
        let (r, f) = (repo.to_str().unwrap(), folder.to_str().unwrap());
        assert_eq!(
            e,
            format!(
                "git keeps {} as a locked worktree; unlock it with git -C {} worktree unlock {}",
                untrusted::path(&folder),
                resume::quote(r),
                resume::quote(f)
            )
        );
        assert!(!folder.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A worktree that holds a sandboxed session's clone isn't removed, nor one that's half
    /// made: `--force` would delete the clone with it.
    #[test]
    fn removes_no_worktree_holding_a_clone() {
        let (root, repo) = scratch_repo("holds-clone");
        let lock = hold(&root);
        let made = create(&repo, &root.join("acme-ENG-1"), "ENG-1", None, false).unwrap().path;
        let check = removal_check(&repo, &made, None).unwrap().unwrap();
        let mut r = crate::clone::tests::record(crate::clone::Stage::Ready);
        (r.path, r.real) =
            (made.join("clone"), std::fs::canonicalize(&made).unwrap().join("clone"));
        crate::clone::hand_over(&[r]);
        let e = remove(&repo, &check, None, &lock).unwrap_err();
        assert!(e.contains("clone"), "{e}");
        assert!(made.is_dir());
        assert!(remove_unfinished(&repo, &made).unwrap_err().contains("clone"));
        crate::clone::hand_over(&[]);
        assert!(remove(&repo, &check, None, &lock).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A folder's name is shown as it is, two spaces and all, with only a hidden character
    /// escaped; a command to copy is given only when it would name the real folder.
    #[test]
    fn names_a_folder_as_it_is_called() {
        let (root, repo) = scratch_repo("odd-folder");
        let lock = hold(&root);
        let spaced = root.join("acme  ENG-1\u{a0}x");
        // A zero-width space: git lists the folder, which it can't for one with a line break.
        let odd = root.join("acme ENG-2\u{200b}x");
        let made = create(&repo, &spaced, "ENG-1", None, false).unwrap().path;
        let check = removal_check(&repo, &made, None).unwrap().unwrap();
        let removed = remove(&repo, &check, None, &lock).unwrap();
        assert!(removed.starts_with(&format!("Removed {}", spaced.display())), "{removed}");
        let made = create(&repo, &odd, "ENG-2", None, false).unwrap().path;
        let check = removal_check(&repo, &made, None).unwrap().unwrap();
        let removed = remove(&repo, &check, None, &lock).unwrap();
        let escaped = format!("Removed {}/acme ENG-2\\u{{200b}}x", root.display());
        assert!(removed.starts_with(&escaped), "{removed}");

        // Locked and gone: the command can't name the folder, so it names the repository and how
        // to find the folder there.
        create(&repo, &odd, "ENG-2", None, false).unwrap();
        assert!(ok(&git(&repo, &["worktree", "lock", &odd.to_string_lossy()])));
        std::fs::remove_dir_all(&odd).unwrap();
        let e = create(&repo, &odd, "ENG-2", None, false).unwrap_err();
        let r = resume::quote(repo.to_str().unwrap());
        assert!(
            e.ends_with(&format!(
                "as a locked worktree; unlock it with git -C {r} worktree unlock FOLDER, taking \
                 FOLDER from git -C {r} worktree list"
            )),
            "{e}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_command_to_copy_names_the_real_folders() {
        let (repo, folder) = (Path::new("/src/My  Projects/acme"), Path::new("/src/acme-ENG-1"));
        assert_eq!(
            git_to_copy(repo, "worktree unlock", folder, "unlock it"),
            "unlock it with git -C '/src/My  Projects/acme' worktree unlock /src/acme-ENG-1"
        );
        let hidden = Path::new("/src/acme\u{202e}1-GNE");
        assert_eq!(
            git_to_copy(repo, "worktree remove --force --force", hidden, "remove it"),
            "remove it with git -C '/src/My  Projects/acme' worktree remove --force --force \
             FOLDER, taking FOLDER from git -C '/src/My  Projects/acme' worktree list"
        );
        // A backslash: fish reads it as an escape even in single quotes.
        for (repo, folder) in [(Path::new("/src/a\\b"), folder), (hidden, folder)] {
            assert_eq!(
                git_to_copy(repo, "worktree unlock", folder, "unlock it"),
                "unlock it with git worktree unlock FOLDER in the repository, taking FOLDER \
                 from git worktree list"
            );
        }
        let slashed = git_to_copy(repo, "worktree unlock", Path::new("/src/acme\\"), "unlock it");
        let taking = "FOLDER, taking FOLDER from git -C '/src/My  Projects/acme' worktree list";
        assert!(slashed.ends_with(taking), "{slashed}");
    }

    #[test]
    fn removes_only_what_loses_nothing() {
        let (root, repo) = scratch_repo("remove");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        let add = |key: &str| {
            create(&repo, &folder_path(BESIDE, &repo, key), key, None, false).unwrap().path
        };

        // Fresh from main: nothing to lose, and the branch has nothing main lacks.
        let clean = add("ENG-1");
        let check = removal_check(&repo, &clean, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("ENG-1")));

        let dirty = add("ENG-2");
        sh(&dirty, "echo x >> new.txt && git add new.txt && echo y > loose.txt");
        assert_eq!(
            removal_check(&repo, &dirty, None).unwrap().unwrap().problems,
            ["1 uncommitted file", "1 untracked file"]
        );

        // A commit only here would be lost; unmerged, the branch stays.
        let ahead = add("ENG-3");
        sh(&ahead, &format!("git {id} commit -q --allow-empty -m work"));
        let check = removal_check(&repo, &ahead, None).unwrap().unwrap();
        assert_eq!(
            (check.problems.as_slice(), check.branch.as_deref()),
            (&["1 unpushed commit".to_string()][..], None)
        );
        sh(&ahead, "git push -q origin ENG-3");
        let pushed = removal_check(&repo, &ahead, None).unwrap().unwrap();
        assert_eq!((pushed.safe(), pushed.branch.as_deref()), (true, None));
        let pr_head = rev(&ahead, "HEAD").unwrap();
        assert_eq!(
            removal_check(&repo, &ahead, Some(&pr_head)).unwrap().unwrap().branch.as_deref(),
            Some("ENG-3")
        );

        // Removing takes the folder, and the branch only when merged.
        assert!(remove(&repo, &pushed, None, &lock).unwrap().starts_with("Removed"));
        assert!(!ahead.exists());
        assert!(ok(&git(&repo, &["rev-parse", "--verify", "--quiet", "refs/heads/ENG-3"])));
        remove(&repo, &removal_check(&repo, &clean, None).unwrap().unwrap(), None, &lock).unwrap();
        assert!(!ok(&git(&repo, &["rev-parse", "--verify", "--quiet", "refs/heads/ENG-1"])));

        // Never the main checkout, nor a folder that isn't a worktree any more.
        assert_eq!(removal_check(&repo, &repo, None), Ok(None));
        assert_eq!(removal_check(&repo, &clean, None), Ok(None));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Without a remote nothing is pushed, so the main checkout's branch is what a commit must be
    /// on: a fresh worktree loses nothing, and one with work of its own stays until it's merged.
    #[test]
    fn without_a_remote_checks_commits_against_the_main_checkouts_branch() {
        let (root, repo) = scratch_repo("local");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        sh(&repo, "git remote remove origin");
        let add = |key: &str| {
            create(&repo, &folder_path(BESIDE, &repo, key), key, None, false).unwrap().path
        };

        let clean = add("ENG-1");
        let check = removal_check(&repo, &clean, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("ENG-1")));

        let ahead = add("ENG-2");
        sh(&ahead, &format!("git {id} commit -q --allow-empty -m work"));
        let check = removal_check(&repo, &ahead, None).unwrap().unwrap();
        assert_eq!(
            (check.problems.as_slice(), check.branch.as_deref()),
            (&["1 commit not on main (no remote)".to_string()][..], None)
        );
        assert_eq!(check.kept_because(), "it has 1 commit not on main (no remote)");

        // Merged into main: nothing is lost, and the branch goes too.
        sh(&repo, "git merge -q --ff-only ENG-2");
        let merged = removal_check(&repo, &ahead, None).unwrap().unwrap();
        assert_eq!((merged.safe(), merged.branch.as_deref()), (true, Some("ENG-2")));
        assert!(remove(&repo, &merged, None, &lock).unwrap().starts_with("Removed"));
        assert!(!ok(&git(&repo, &["rev-parse", "--verify", "--quiet", "refs/heads/ENG-2"])));

        // A detached main checkout is on no branch: the other branches count instead, main among
        // them, while the worktree's own doesn't.
        let detached = add("ENG-3");
        sh(&repo, "git checkout -q --detach");
        let check = removal_check(&repo, &detached, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, None));
        sh(&detached, &format!("git {id} commit -q --allow-empty -m work"));
        let check = removal_check(&repo, &detached, None).unwrap().unwrap();
        assert_eq!(check.problems, ["1 commit on no other branch (no remote)"]);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A tag named like the main checkout's branch makes `symbolic-ref --short` say `heads/main`:
    /// the check and the default branch still find `main`.
    #[test]
    fn without_a_remote_a_tag_named_like_the_branch_changes_nothing() {
        let (root, repo) = scratch_repo("tagged");
        let id = "-c user.name=t -c user.email=t@example.com";
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        sh(&repo, "git remote remove origin && git tag main");
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-1"), "ENG-1", None, false).unwrap().path;
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("ENG-1")));
        sh(&wt, &format!("git {id} commit -q --allow-empty -m work"));
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert_eq!(check.problems, ["1 commit not on main (no remote)"]);
        assert_eq!(
            default_branch_of(&repo),
            DefaultBranch { name: "main".into(), start: "HEAD (main): no remote".into() }
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// `status.showUntrackedFiles=no` hides new files from `git status`, and from the check `git
    /// worktree remove` runs itself before deleting: the removal check asks for them anyway, so a
    /// worktree with a new file stays.
    #[test]
    fn sees_untracked_files_the_settings_hide() {
        let (root, repo) = scratch_repo("hidden");
        let lock = hold(&root);
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-4"), "ENG-4", None, false).unwrap().path;
        let clean = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert!(clean.safe());
        // Set in the repository, which its worktrees share.
        assert!(ok(&git(&repo, &["config", "status.showUntrackedFiles", "no"])));
        std::fs::write(wt.join("notes.txt"), "work\n").unwrap();
        assert_eq!(
            removal_check(&repo, &wt, None).unwrap().unwrap().problems,
            ["1 untracked file"]
        );
        // Removing with the check from before the file finds it now and keeps the folder.
        assert!(remove(&repo, &clean, None, &lock).unwrap_err().contains("1 untracked file"));
        assert!(wt.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// An ignored symlink holds no content, and `git worktree remove` deletes the link, never its
    /// target, so it doesn't keep the worktree (maintainers link their notes into every one);
    /// an ignored file beside it still does.
    #[test]
    fn ignored_symlinks_do_not_count() {
        let (root, repo) = scratch_repo("links");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        std::fs::write(root.join("notes.md"), "notes\n").unwrap();
        std::fs::create_dir(root.join("shared")).unwrap();
        std::fs::write(root.join("shared/a"), "a\n").unwrap();
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-6"), "ENG-6", None, false).unwrap().path;
        sh(
            &wt,
            &format!(
                "printf 'notes.md\\nlocal\\n.env\\n' > .gitignore && git add .gitignore \
                 && git {id} commit -q -m ignore && git push -q origin ENG-6 \
                 && ln -s ../notes.md notes.md && ln -s ../shared local"
            ),
        );
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert!(check.safe(), "{:?}", check.ignored);
        std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
        assert_eq!(removal_check(&repo, &wt, None).unwrap().unwrap().ignored, [".env"]);
        std::fs::remove_file(wt.join(".env")).unwrap();
        remove(&repo, &check, None, &lock).unwrap();
        assert!(!wt.exists());
        assert_eq!(std::fs::read_to_string(root.join("notes.md")).unwrap(), "notes\n");
        assert_eq!(std::fs::read_to_string(root.join("shared/a")).unwrap(), "a\n");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A repository inside the worktree brings its own configuration, and git run inside it runs
    /// what that names. A session can make one, so the check has git look at none: the commands
    /// stay unrun, and the worktree is kept, as nobody looked at what the repository holds. One
    /// that's untracked or ignored is a file like any other; one the index names that was never
    /// checked out holds nothing while its folder is empty.
    #[test]
    fn never_looks_inside_a_nested_repository() {
        let (root, repo) = scratch_repo("nested");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-6"), "ENG-6", None, false).unwrap().path;
        for name in ["added", "loose", "ignored"] {
            git::trap::plant(&wt.join(name), &root);
        }
        sh(
            &wt,
            &format!(
                "echo ignored/ > .gitignore && git add .gitignore added 2>/dev/null && \
                 mkdir absent && \
                 git update-index --add --cacheinfo 160000,$(git rev-parse HEAD),absent && \
                 git {id} commit -q -m nested && git push -q origin ENG-6"
            ),
        );
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert_eq!(check.problems, ["1 untracked file", "1 nested repository (not checked)"]);
        assert_eq!(check.ignored, ["ignored/"]);
        // A second one says how many.
        git::trap::plant(&wt.join("second"), &root);
        sh(&wt, &format!("git add second 2>/dev/null && git {id} commit -q -m second"));
        let problems = removal_check(&repo, &wt, None).unwrap().unwrap().problems;
        assert!(
            problems.contains(&"2 nested repositories (not checked)".to_string()),
            "{problems:?}"
        );
        // Removing checks again, and stops there too, whatever the dialog was shown.
        let cleared = RemoveCheck { problems: vec![], ignored: vec![], ..check };
        let err = remove(&repo, &cleared, None, &lock).unwrap_err();
        assert!(err.contains("nested repositor"), "{err}");
        assert!(wt.join("added/f").exists());
        assert_eq!(git::trap::sprung(&root), [] as [&str; 0]);
        // The trap was live all along: a status that looks inside runs both commands.
        git::trap::spring(&wt);
        assert_eq!(git::trap::sprung(&root), ["ran-filter", "ran-fsmonitor"]);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A session can write the main checkout, `.claude/worktrees/` included. A link put on the way
    /// to a worktree's folder while it's being made, or in its place, is refused rather than
    /// followed by `git worktree add`. One that was there before is the user's own, and the
    /// worktree goes where it leads, as it always did.
    #[test]
    fn never_makes_a_worktree_through_a_link_put_there_meanwhile() {
        let (root, repo) = scratch_repo("linked-folder");
        let away = root.join("away");
        std::fs::create_dir_all(&away).unwrap();
        let inside = folder_path(INSIDE, &repo, "ENG-11");
        let worktrees = inside.parent().unwrap();
        // As `create` sees it before it fetches: the folder for inside worktrees isn't made yet.
        let led = inside.parent().map(leads_to);
        assert_eq!(not_plain(&inside, led.as_deref()), None);
        // Made as a folder meanwhile, as by another ticket's worktree: still the same place.
        std::fs::create_dir_all(worktrees).unwrap();
        assert_eq!(not_plain(&inside, led.as_deref()), None);
        // Swapped for a link meanwhile: nothing is made where it leads.
        std::fs::remove_dir(worktrees).unwrap();
        std::os::unix::fs::symlink(&away, worktrees).unwrap();
        let why = not_plain(&inside, led.as_deref()).unwrap();
        assert!(why.contains("changed while the worktree was being made"), "{why}");
        // A link where the worktree itself goes.
        std::fs::remove_file(worktrees).unwrap();
        std::fs::create_dir_all(worktrees).unwrap();
        std::os::unix::fs::symlink(&away, &inside).unwrap();
        assert!(not_plain(&inside, led.as_deref()).unwrap().contains("appeared"));
        assert!(std::fs::read_dir(&away).unwrap().next().is_none());
        // A link that was there all along: the worktree is made where it leads.
        std::fs::remove_file(&inside).unwrap();
        std::fs::remove_dir(worktrees).unwrap();
        std::os::unix::fs::symlink(&away, worktrees).unwrap();
        let made = create(&repo, &inside, "ENG-11", None, false).unwrap();
        assert!(made.made && away.join(inside.file_name().unwrap()).join(".git").exists());
        let beside = folder_path(BESIDE, &repo, "ENG-12");
        assert_eq!(not_plain(&beside, beside.parent().map(leads_to).as_deref()), None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// No worktree is made at, in or around a sandboxed session's clone, as written or where a
    /// link to its folder leads.
    #[test]
    fn never_makes_a_worktree_near_a_clone() {
        let (root, repo) = scratch_repo("near-clone");
        let clones = root.join("clones");
        std::fs::create_dir_all(clones.join("c")).unwrap();
        let mut r = crate::clone::tests::record(crate::clone::Stage::Ready);
        (r.path, r.real) = (clones.join("c"), std::fs::canonicalize(clones.join("c")).unwrap());
        crate::clone::hand_over(&[r]);
        let why = create(&repo, &clones.join("c/ENG-1"), "ENG-1", None, false).unwrap_err();
        assert!(why.contains("pick another folder"), "{why}");
        std::os::unix::fs::symlink(clones.join("c"), root.join("link")).unwrap();
        let why = create(&repo, &root.join("link/ENG-2"), "ENG-2", None, false).unwrap_err();
        assert!(why.contains("pick another folder"), "{why}");
        assert!(std::fs::read_dir(clones.join("c")).unwrap().next().is_none());
        crate::clone::forget_guard();
        let _ = std::fs::remove_dir_all(root);
    }

    /// A sandboxed session can write a `commondir` into the main checkout's git folder, pointing git
    /// at a folder whose configuration names commands. taskman's own git names the git folders
    /// outright (`git::command_in`), so creating a worktree, fetching, listing worktrees, reading
    /// the remotes and checking a worktree before removing it run none of them.
    #[test]
    fn never_follows_a_redirected_git_folder() {
        let (root, repo) = scratch_repo("redirected");
        let lock = hold(&root);
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-9"), "ENG-9", None, false).unwrap().path;
        git::trap::redirect(&repo, &root);
        fetch(&repo).unwrap();
        create(&repo, &folder_path(BESIDE, &repo, "ENG-10"), "ENG-10", None, false).unwrap();
        assert_eq!(github::worktrees(&repo).map(|w| w.len()), Some(3));
        let _ = github::default_repo(&repo);
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert!(check.safe(), "{check:?}");
        remove(&repo, &check, None, &lock).unwrap();
        assert!(!wt.exists());
        assert_eq!(git::trap::sprung(&root), [] as [&str; 0]);
        // The trap was live: git as a user runs it follows the pointer.
        git::trap::follow(&repo);
        let ran = git::trap::sprung(&root);
        assert!(ran.contains(&"ran-redirected-fsmonitor".to_string()), "{ran:?}");
        assert!(ran.contains(&"ran-redirected-upload-pack".to_string()), "{ran:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// The repository's hooks run as they did. A `post-checkout` that sets a new worktree up by
    /// working in another repository is told nothing of the project's git folders, which would
    /// send its own git to the wrong one.
    #[test]
    fn a_post_checkout_hook_can_still_work_in_another_repository() {
        let (root, repo) = scratch_repo("hook-env");
        let sh = |dir: &Path, cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        };
        // Written by the shell, so no thread of the tests holds the file open when git runs it.
        let hook = format!(
            "mkdir -p .git/hooks && cat > .git/hooks/post-checkout <<'HOOK' && chmod +x .git/hooks/post-checkout\n\
             #!/bin/sh\n\
             env | grep '^GIT_' > '{root}/hook.env'\n\
             git init -q '{root}/tool' || exit 0\n\
             git -C '{root}/tool' -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m tool || exit 0\n\
             touch '{root}/hook.ok'\n\
             HOOK\n",
            root = root.display()
        );
        sh(&repo, &hook);
        create(&repo, &folder_path(BESIDE, &repo, "ENG-9"), "ENG-9", None, false).unwrap();
        let env = std::fs::read_to_string(root.join("hook.env")).unwrap();
        assert!(root.join("hook.ok").exists(), "the hook's own git failed, given:\n{env}");
        for var in ["GIT_DIR=", "GIT_COMMON_DIR=", "GIT_WORK_TREE="] {
            assert!(!env.lines().any(|l| l.starts_with(var)), "{env}");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// The removal check runs git in a ticket's worktree. Its record's `commondir`, rewritten to
    /// name a folder with a configuration of its own, decides nothing: that configuration's file
    /// monitor never runs, nor the filter it defines for a file the check has to read.
    #[test]
    fn the_removal_check_never_follows_a_worktrees_redirected_record() {
        let (root, repo) = scratch_repo("redirected-record");
        let sh = |dir: &Path, cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        };
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-9"), "ENG-9", None, false).unwrap().path;
        sh(
            &wt,
            "echo '* filter=trap' > .gitattributes && echo a > f && git add -A && \
             git -c user.name=t -c user.email=t@example.com commit -q -m f && echo b > f",
        );
        git::trap::redirect_record(&repo, wt.file_name().unwrap().to_str().unwrap(), &root);
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert!(!check.safe(), "a changed file: {check:?}");
        assert_eq!(git::trap::sprung(&root), [] as [&str; 0]);
        // The trap was live: git as a user runs it there follows the record's pointer.
        git::trap::spring(&wt);
        let ran = git::trap::sprung(&root);
        assert!(ran.contains(&"ran-redirected-filter".to_string()), "{ran:?}");
        assert!(ran.contains(&"ran-redirected-fsmonitor".to_string()), "{ran:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A worktree's own `.git` file is in its session's reach. Rewritten to name another
    /// repository, it changes nothing the check reads, and git itself then won't remove the
    /// worktree, without looking inside it.
    #[test]
    fn a_worktree_whose_git_file_was_rewritten_is_checked_by_its_record_and_kept() {
        let (root, repo) = scratch_repo("rewritten-git-file");
        let lock = hold(&root);
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-9"), "ENG-9", None, false).unwrap().path;
        git::trap::point(&wt, &root);
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert!(check.safe(), "{check:?}");
        assert!(remove(&repo, &check, None, &lock).is_err());
        assert!(wt.exists());
        assert_eq!(git::trap::sprung(&root), [] as [&str; 0]);
        // The trap was live: git as a user runs it there goes by the file.
        git::trap::spring(&wt);
        assert_eq!(git::trap::sprung(&root), ["ran-pointed-fsmonitor"]);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A folder the repository's records don't name is none of its worktrees, whatever its own
    /// `.git` file says: there's nothing to check or remove, and git isn't run in it.
    #[test]
    fn a_worktree_no_record_names_is_left_alone() {
        let (root, repo) = scratch_repo("unrecorded");
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-9"), "ENG-9", None, false).unwrap().path;
        let record = repo.join(".git/worktrees").join(wt.file_name().unwrap());
        let elsewhere = format!("{}\n", root.join("elsewhere/.git").display());
        std::fs::write(record.join("gitdir"), elsewhere).unwrap();
        assert!(removal_check(&repo, &wt, None).unwrap().is_none());
        let refused = checked_in(&repo, &wt, &["status"]).unwrap_err();
        assert!(refused.starts_with("git isn't run in "), "{refused}");
        assert!(refused.contains("has no worktree record that names it"), "{refused}");
        assert!(wt.join(".git").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A cache's tag is read as the file it is: a link in its place isn't followed, and a named
    /// pipe there doesn't hold the check up.
    #[test]
    fn a_cache_tag_is_a_regular_file_or_no_tag() {
        let dir = crate::store::scratch::dir().join("cache-tag");
        let (real, linked, piped) = (dir.join("real"), dir.join("linked"), dir.join("piped"));
        for d in [&real, &linked, &piped] {
            std::fs::create_dir_all(d).unwrap();
        }
        let tag = [CACHEDIR_SIGNATURE, &b"\n# made by a test\n"[..]].concat();
        std::fs::write(real.join("CACHEDIR.TAG"), tag).unwrap();
        std::os::unix::fs::symlink(real.join("CACHEDIR.TAG"), linked.join("CACHEDIR.TAG")).unwrap();
        let fifo = std::ffi::CString::new(piped.join("CACHEDIR.TAG").to_str().unwrap()).unwrap();
        // SAFETY: a NUL-terminated path of the test's own.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        // On a thread, so a check that waits on the pipe fails the test rather than hang it.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send([&real, &linked, &piped].map(|d| tagged_cache(d)));
        });
        let found = rx.recv_timeout(Duration::from_secs(20)).expect("the check waited on a pipe");
        assert_eq!(found, [true, false, false]);
    }

    /// Fetching a submodule runs git in its folder under `.git/modules`, under the configuration
    /// kept there, which a session can write as it can the rest of the shared git folder.
    /// taskman's fetch takes the repository's own branches and leaves submodules alone.
    #[test]
    fn fetch_leaves_submodules_alone() {
        let (root, repo) = scratch_repo("fetch-submodule");
        let sh = |dir: &Path, cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        let file = "-c protocol.file.allow=always";
        // A submodule checked out in the main checkout, from a remote beside origin.
        sh(
            &root,
            &format!(
                "git init -q --bare -b main sub.git && git clone -q sub.git sub 2>/dev/null && \
                 cd sub && git {id} commit -q --allow-empty -m s1 && git push -q origin main"
            ),
        );
        sh(
            &repo,
            &format!(
                "git fetch -q origin && git merge -q --ff-only origin/main && \
                 git {file} submodule add -q ../sub.git x 2>/dev/null && \
                 git {id} commit -q -m 'add x' && git push -q origin main && \
                 git config protocol.file.allow always"
            ),
        );
        // Then both remotes move on: origin's main now wants a commit of the submodule's that
        // this clone doesn't have, which is when a fetch goes into a submodule unasked.
        let s2 = sh(
            &root.join("sub"),
            &format!(
                "git {id} commit -q --allow-empty -m s2 && git push -q origin main && \
                 git rev-parse HEAD"
            ),
        );
        sh(
            &root.join("other"),
            &format!(
                "git pull -q --ff-only origin main && \
                 git update-index --cacheinfo 160000,{s2},x && \
                 git {id} commit -q -m 'move x on' && git push -q origin main"
            ),
        );
        // What a session can write: the submodule's own configuration, in the shared git folder.
        let mark = root.join("ran-upload-pack");
        sh(
            &repo,
            &format!(
                "git -C .git/modules/x config remote.origin.uploadpack \
                 \"touch '{}'; git-upload-pack\"",
                mark.display()
            ),
        );
        let before = rev(&repo, "refs/remotes/origin/main").unwrap();
        fetch(&repo).unwrap();
        assert_ne!(rev(&repo, "refs/remotes/origin/main").unwrap(), before);
        assert!(!mark.exists());
        // The trap was live: the same fetch as git runs it by default goes into the submodule.
        sh(
            &repo,
            &format!("git update-ref refs/remotes/origin/main {before} && git fetch -q origin"),
        );
        assert!(mark.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Edits to files marked assume-unchanged or skip-worktree don't show in `git status`, and
    /// `git worktree remove` deletes them: the check reads the files itself. One off the disk, as
    /// a sparse checkout leaves skip-worktree files, is nothing to lose.
    #[test]
    fn keeps_edits_hidden_from_git_status() {
        let (root, repo) = scratch_repo("hidden-edits");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-5"), "ENG-5", None, false).unwrap().path;
        sh(
            &wt,
            &format!(
                "printf 'a=1\\n' > config.ini && printf 'b=1\\n' > local.ini \
                 && ln -s config.ini link && git add -A && git {id} commit -q -m config \
                 && git push -q origin ENG-5 \
                 && git update-index --assume-unchanged config.ini link \
                 && git update-index --skip-worktree local.ini"
            ),
        );
        let clean = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert!(clean.safe(), "{:?}", clean.problems);
        sh(
            &wt,
            "printf 'a=2\\n' > config.ini && printf 'b=2\\n' > local.ini && ln -sfn local.ini link",
        );
        let status = git(&wt, &STATUS).unwrap().stdout;
        assert!(
            status.is_empty(),
            "git status shows the edits: {}",
            String::from_utf8_lossy(&status)
        );
        let problems = |wt: &Path| removal_check(&repo, wt, None).unwrap().unwrap().problems;
        assert_eq!(
            problems(&wt),
            ["3 changed files hidden from git status (assume-unchanged, skip-worktree)"]
        );
        std::fs::remove_file(wt.join("local.ini")).unwrap();
        assert_eq!(problems(&wt), ["2 changed files hidden from git status (assume-unchanged)"]);
        assert!(remove(&repo, &clean, None, &lock).unwrap_err().contains("hidden from git status"));
        assert_eq!(std::fs::read_to_string(wt.join("config.ini")).unwrap(), "a=2\n");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A rebase or merge that stopped part-way keeps the edits it stashed (`--autostash`) in the
    /// worktree's git folder alone, which goes with the worktree: with the conflict resolved to
    /// what HEAD has, `git status` shows nothing and no stash lists them.
    #[test]
    fn keeps_edits_a_stopped_rebase_or_merge_stashed() {
        let (root, repo) = scratch_repo("autostash");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        let theirs = |text: &str| {
            sh(
                &root.join("other"),
                &format!(
                    "echo {text} > f && echo base > notes && git add -A && \
                     git {id} commit -q -m {text} && git push -q origin main"
                ),
            );
        };
        for (key, start, end, why) in [
            ("ENG-1", "rebase --merge", "rebase --abort", "a rebase in progress"),
            ("ENG-2", "rebase --apply", "rebase --abort", "a rebase or git am in progress"),
            ("ENG-3", "merge", "merge --abort", "edits stashed by a merge in progress"),
        ] {
            theirs(&format!("before-{key}"));
            let wt =
                create(&repo, &folder_path(BESIDE, &repo, key), key, None, false).unwrap().path;
            sh(
                &wt,
                &format!(
                    "echo mine > f && git {id} commit -q -a -m mine && git push -q origin {key}"
                ),
            );
            let clean = removal_check(&repo, &wt, None).unwrap().unwrap();
            assert!(clean.safe(), "{key}: {clean:?}");
            theirs(&format!("after-{key}"));
            sh(
                &wt,
                &format!(
                    "echo edit >> notes && git fetch -q origin && \
                     ! git {id} {start} --autostash origin/main && \
                     git checkout -q --ours f && git add f"
                ),
            );
            let status = git(&wt, &STATUS).unwrap().stdout;
            assert!(status.is_empty(), "{key}: {}", String::from_utf8_lossy(&status));
            let check = removal_check(&repo, &wt, None).unwrap().unwrap();
            assert_eq!(check.problems, [why], "{key}");
            // Removing checks again, and stops there too, whatever the dialog was shown.
            assert!(remove(&repo, &clean, None, &lock).unwrap_err().contains(why), "{key}");
            // Ended, it puts the edits back where the check sees them; without them it can go.
            sh(&wt, &format!("git {id} {end}"));
            let check = removal_check(&repo, &wt, None).unwrap().unwrap();
            assert_eq!(check.problems, ["1 uncommitted file"], "{key}");
            sh(&wt, "git checkout -q notes");
            // A merge stopped with nothing stashed holds no edits, so it doesn't keep it.
            if start == "merge" {
                sh(
                    &wt,
                    &format!(
                        "! git {id} merge origin/main && git checkout -q --ours f && git add f && \
                         git rev-parse -q --verify MERGE_HEAD"
                    ),
                );
            }
            let check = removal_check(&repo, &wt, None).unwrap().unwrap();
            remove(&repo, &check, None, &lock).unwrap();
            assert!(!wt.exists(), "{key}");
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// git shows nothing of what's in the folder of a submodule that was never checked out, and
    /// `git worktree remove` deletes it: only an empty one, as git makes it, holds nothing.
    #[test]
    fn keeps_files_in_a_submodule_folder_never_checked_out() {
        use std::os::unix::fs::PermissionsExt;
        let (root, repo) = scratch_repo("submodule-files");
        let lock = hold(&root);
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-5"), "ENG-5", None, false).unwrap().path;
        let sh = |cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(&wt).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        };
        sh("git update-index --add --cacheinfo 160000,$(git rev-parse HEAD),vendor && \
            git -c user.name=t -c user.email=t@example.com commit -q -m vendor && \
            git push -q origin ENG-5 && mkdir vendor");
        let check = || removal_check(&repo, &wt, None).unwrap().unwrap();
        let empty = check();
        assert!(empty.safe(), "{empty:?}");
        let vendor = wt.join("vendor");
        std::fs::write(vendor.join("new.c"), "work").unwrap();
        let status = git(&wt, &["status", "--porcelain", "--untracked-files=all"]).unwrap().stdout;
        assert!(status.is_empty(), "{}", String::from_utf8_lossy(&status));
        let why = "files in a submodule folder never checked out (vendor)";
        assert_eq!(check().problems, [why]);
        assert!(remove(&repo, &empty, None, &lock).unwrap_err().contains(why));
        assert!(vendor.join("new.c").exists());
        // One that can't be read can't be called empty (root reads it all the same).
        std::fs::set_permissions(&vendor, PermissionsExt::from_mode(0o000)).unwrap();
        let unread = check().problems;
        std::fs::set_permissions(&vendor, PermissionsExt::from_mode(0o755)).unwrap();
        assert_eq!(unread, [why]);
        // Emptied, or gone altogether, it's nothing to lose; nor is what Finder leaves there, a
        // file only.
        std::fs::remove_file(vendor.join("new.c")).unwrap();
        assert!(check().safe());
        std::fs::create_dir(vendor.join(".DS_Store")).unwrap();
        assert_eq!(check().problems, [why]);
        std::fs::remove_dir(vendor.join(".DS_Store")).unwrap();
        std::fs::write(vendor.join(".DS_Store"), "").unwrap();
        assert!(check().safe());
        std::fs::remove_file(vendor.join(".DS_Store")).unwrap();
        std::fs::remove_dir(&vendor).unwrap();
        assert!(!check().problems.contains(&why.to_string()));
        std::fs::create_dir(&vendor).unwrap();
        remove(&repo, &check(), None, &lock).unwrap();
        assert!(!wt.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// `git status` leaves ignored files out and `git worktree remove` deletes them: a clean,
    /// pushed worktree with an ignored `.env` must stay unless the user chooses to delete it.
    #[test]
    fn keeps_ignored_files_but_not_tagged_caches() {
        let (root, repo) = scratch_repo("ignored");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        let tag = "printf 'Signature: 8a477f597d28d172789f06886806bc55\\n# a cache\\n'";
        // Pushed, with a .gitignore of its own: nothing but ignored files to lose.
        let add = |key: &str| {
            let wt =
                create(&repo, &folder_path(BESIDE, &repo, key), key, None, false).unwrap().path;
            sh(
                &wt,
                &format!(
                    "printf '.env\\n*.db\\ntarget/\\nbuild/\\n*.DS_Store\\ndesktop.ini\\n' > .gitignore && git add .gitignore && git {id} commit -q -m ignore && git push -q origin {key}"
                ),
            );
            wt
        };

        // Cargo's target/, tagged, and pytest's cache, which ignores itself: rebuildable.
        let caches = add("ENG-1");
        sh(
            &caches,
            &format!(
                "mkdir -p target/debug .pytest_cache/v && echo x > target/debug/app && {tag} > target/CACHEDIR.TAG \\
                 && echo '*' > .pytest_cache/.gitignore && echo y > .pytest_cache/v/c && {tag} > .pytest_cache/CACHEDIR.TAG"
            ),
        );
        // The OS's folder metadata, wherever it is, isn't work either.
        sh(
            &caches,
            "mkdir -p sub && touch sub/kept && git add sub && git -c user.name=t -c user.email=t@example.com commit -q -m sub && git push -q origin ENG-1 \\
             && touch .DS_Store sub/.DS_Store sub/Thumbs.db desktop.ini",
        );
        let check = removal_check(&repo, &caches, None).unwrap().unwrap();
        assert!(check.safe(), "{check:?}");
        remove(&repo, &check, None, &lock).unwrap();
        assert!(!caches.exists());

        // An ignored .env beside the cache: kept, and named.
        let env = add("ENG-2");
        sh(&env, &format!("echo SECRET=1 > .env && mkdir target && {tag} > target/CACHEDIR.TAG"));
        let check = removal_check(&repo, &env, None).unwrap().unwrap();
        assert_eq!(check.ignored, [".env"]);
        assert!(!check.safe() && check.safe_but_ignored());
        assert_eq!(check.kept_because(), "it has ignored files: .env");

        // A CACHEDIR.TAG without the signature, or a folder git reports whole that holds a cache
        // among other files, isn't a cache.
        let fake = add("ENG-3");
        sh(
            &fake,
            "mkdir -p build/out && echo work > build/out/a && echo nope > build/CACHEDIR.TAG",
        );
        sh(
            &fake,
            &format!(
                "mkdir -p notes/target && echo n > notes/n.db && {tag} > notes/target/CACHEDIR.TAG"
            ),
        );
        // Nor is a folder git reports whole for holding only OS metadata, or a file merely named
        // like it.
        sh(&fake, "mkdir meta && touch meta/.DS_Store x.DS_Store");
        let check = removal_check(&repo, &fake, None).unwrap().unwrap();
        assert_eq!(check.ignored, ["build/", "meta/", "notes/", "x.DS_Store"]);
        assert!(!check.safe());

        // An ignored file written after a clean check: kept, and the file with it.
        let late = add("ENG-4");
        let check = removal_check(&repo, &late, None).unwrap().unwrap();
        assert!(check.safe());
        sh(&late, "echo rows > data.db");
        assert_eq!(
            remove(&repo, &check, None, &lock),
            Err("it has new ignored files: data.db".into())
        );
        assert!(late.join("data.db").exists());

        // Removing anyway deletes what the check listed, but not files that came after it.
        let check = removal_check(&repo, &env, None).unwrap().unwrap();
        sh(&env, "echo more > local.db");
        assert_eq!(
            remove(&repo, &check, None, &lock),
            Err("it has new ignored files: local.db".into())
        );
        assert!(env.join(".env").exists());
        let check = removal_check(&repo, &env, None).unwrap().unwrap();
        assert_eq!(check.ignored, [".env", "local.db"]);
        assert!(remove(&repo, &check, None, &lock).unwrap().starts_with("Removed"));
        assert!(!env.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn names_some_files() {
        let names = |n: &[&str]| some_of(&n.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(names(&[]), "");
        assert_eq!(names(&[".env"]), ".env");
        assert_eq!(names(&[".env", "data.db"]), ".env and data.db");
        assert_eq!(names(&[".env", "data.db", "notes/"]), ".env, data.db and notes/");
        assert_eq!(names(&[".env", "data.db", "a", "b"]), ".env, data.db and 2 more");
        // A file's name can hold a terminal's escape sequence.
        assert_eq!(names(&["a\x1b]52;c;eA==\x07b"]), "a ]52;c;eA== b");
    }

    /// A squash-merged PR whose branch GitHub deleted: the commits it merged are on no remote, and
    /// only the PR's head commit vouches for them.
    #[test]
    fn keeps_commits_made_after_the_merge() {
        let (root, repo) = scratch_repo("after-merge");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        let branch_at = |b: &str| rev(&repo, &format!("refs/heads/{b}"));
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-5"), "ENG-5", None, false).unwrap().path;
        sh(&wt, &format!("git {id} commit -q --allow-empty -m work && git push -q origin ENG-5"));
        let pr_head = rev(&wt, "HEAD").unwrap();
        sh(&wt, "git push -q origin --delete ENG-5 && git fetch -q --prune");
        assert_eq!(
            removal_check(&repo, &wt, None).unwrap().unwrap().problems,
            ["1 unpushed commit"]
        );
        let merged = removal_check(&repo, &wt, Some(&pr_head)).unwrap().unwrap();
        assert_eq!((merged.safe(), merged.branch.as_deref()), (true, Some("ENG-5")));

        // A commit after the merge is in no PR: reported, and the branch kept.
        sh(&wt, &format!("git {id} commit -q --allow-empty -m later"));
        let later = removal_check(&repo, &wt, Some(&pr_head)).unwrap().unwrap();
        assert_eq!(
            (later.problems.as_slice(), later.branch.as_deref()),
            (&["1 unpushed commit".to_string()][..], None)
        );

        // Another ticket's merged PR (ENG-52's, say) vouches for nothing here.
        let other = create(&repo, &folder_path(BESIDE, &repo, "ENG-52"), "ENG-52", None, false)
            .unwrap()
            .path;
        sh(&other, &format!("git {id} commit -q --allow-empty -m theirs"));
        let theirs = rev(&other, "HEAD").unwrap();
        assert_eq!(
            removal_check(&repo, &wt, Some(&theirs)).unwrap().unwrap().problems,
            ["2 unpushed commits"]
        );
        // Nor does a PR head this clone never fetched, or something that isn't a commit id.
        assert!(
            !removal_check(&repo, &wt, Some("0123456789abcdef0123456789abcdef01234567"))
                .unwrap()
                .unwrap()
                .safe()
        );
        assert!(!removal_check(&repo, &wt, Some("--all")).unwrap().unwrap().safe());

        // The dialog's race: its check passed, then the session committed before removal.
        sh(&wt, "git reset -q --hard HEAD~1");
        let check = removal_check(&repo, &wt, Some(&pr_head)).unwrap().unwrap();
        assert!(check.safe());
        sh(&wt, &format!("git {id} commit -q --allow-empty -m during"));
        let during = branch_at("ENG-5").unwrap();
        assert!(
            remove(&repo, &check, Some(&pr_head), &lock).unwrap_err().contains("1 unpushed commit")
        );
        assert!(wt.exists());
        assert_eq!(branch_at("ENG-5").as_deref(), Some(during.as_str()));

        // Moved and pushed: nothing would be lost, but it isn't what was checked, so it stays.
        sh(&wt, "git push -q origin ENG-5");
        assert!(remove(&repo, &check, Some(&pr_head), &lock).unwrap_err().contains("moved"));
        assert!(wt.exists());

        // The branch moved between the worktree going and the branch going: kept.
        sh(&repo, &format!("git worktree remove '{}'", wt.display()));
        assert_eq!(delete_branch(&repo, "ENG-5", &pr_head), Err("it has new commits".into()));
        assert_eq!(branch_at("ENG-5").as_deref(), Some(during.as_str()));
        assert_eq!(delete_branch(&repo, "ENG-5", &during), Ok(()));
        assert_eq!(branch_at("ENG-5"), None);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A worktree whose branch leads to main, as a link made by hand or a checkout of main itself:
    /// removing it takes the folder and leaves main where it was.
    #[test]
    fn never_deletes_main_through_a_worktrees_branch() {
        let (root, repo) = scratch_repo("leads-to-main");
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let main = rev(&repo, "refs/heads/main").unwrap();
        let main_stays =
            || assert_eq!(rev(&repo, "refs/heads/main").as_deref(), Some(main.as_str()));
        let add = |key: &str| {
            create(&repo, &folder_path(BESIDE, &repo, key), key, None, false).unwrap().path
        };

        // A link to main: its own name, read one level from its HEAD on any git, and kept.
        let linked = add("ENG-5");
        sh(&repo, "git symbolic-ref refs/heads/ENG-5 refs/heads/main");
        assert_eq!(own_branch(&repo, &linked).as_deref(), Some("ENG-5"));
        let check = removal_check(&repo, &linked, None).unwrap().unwrap().for_ticket(Some("ENG-5"));
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("ENG-5")));
        let done = remove(&repo, &check, None, &lock).unwrap();
        assert!(done.ends_with("kept branch ENG-5: it's a link to main"), "{done}");
        assert!(!linked.exists());
        main_stays();
        let link = git(&repo, &["symbolic-ref", "--quiet", "refs/heads/ENG-5"]).unwrap();
        assert_eq!(String::from_utf8_lossy(&link.stdout).trim(), "refs/heads/main");

        // main checked out in the worktree: not the ticket's branch, so removal never offers it,
        // and the default branch stays even when asked to delete it.
        let on_main = add("ENG-6");
        sh(&on_main, "git checkout -q --ignore-other-worktrees main");
        let check = removal_check(&repo, &on_main, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("main")));
        assert_eq!(
            removal_check(&repo, &on_main, None).unwrap().unwrap().for_ticket(Some("ENG-6")).branch,
            None
        );
        let done = remove(&repo, &check, None, &lock).unwrap();
        assert!(done.ends_with("kept branch main: it's the default branch"), "{done}");
        assert!(!on_main.exists());
        main_stays();

        // The main checkout on another branch, so git lets the worktree check out main.
        sh(&repo, "git checkout -q -b develop");
        let elsewhere = add("ENG-9");
        sh(&elsewhere, "git checkout -q main");
        let check = removal_check(&repo, &elsewhere, None).unwrap().unwrap();
        assert_eq!(check.for_ticket(Some("ENG-9")).branch, None);
        let check = removal_check(&repo, &elsewhere, None).unwrap().unwrap();
        let done = remove(&repo, &check, None, &lock).unwrap();
        assert!(done.ends_with("kept branch main: it's the default branch"), "{done}");
        main_stays();

        // No remote, so no default branch: main is merged into the main checkout's branch, and
        // only the ticket's own branch goes.
        sh(&repo, "git remote remove origin");
        let local = add("ENG-10");
        sh(&local, "git checkout -q main");
        let check = removal_check(&repo, &local, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("main")));
        let check = check.for_ticket(Some("ENG-10"));
        assert_eq!(check.branch, None);
        let done = remove(&repo, &check, None, &lock).unwrap();
        let place = untrusted::path(&local);
        assert_eq!(
            done,
            format!("Removed {place}; kept branch main: it isn't the ticket's branch (ENG-10)")
        );
        assert!(!local.exists());
        main_stays();
        let _ = std::fs::remove_dir_all(root);
    }

    /// A branch the session renamed isn't the one the ticket recorded: it stays, and removal says
    /// so.
    #[test]
    fn says_why_a_renamed_branch_stays() {
        let (root, repo) = scratch_repo("renamed");
        let lock = hold(&root);
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-7"), "ENG-7", None, false).unwrap().path;
        assert!(ok(&git::run_in(&repo, &wt, &["branch", "-m", "ENG-7", "ENG-7-v2"], GIT_LIMIT)));
        let check = removal_check(&repo, &wt, None).unwrap().unwrap().for_ticket(Some("ENG-7"));
        assert_eq!((check.safe(), check.branch.as_deref()), (true, None));
        let done = remove(&repo, &check, None, &lock).unwrap();
        let place = untrusted::path(&wt);
        assert_eq!(
            done,
            format!("Removed {place}; kept branch ENG-7-v2: it isn't the ticket's branch (ENG-7)")
        );
        assert!(rev(&repo, "refs/heads/ENG-7-v2").is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    /// The default branch and the one HEAD names stay by name, whatever their case, as a
    /// case-insensitive disk holds `MAIN` and `main` in one file; with no `origin/HEAD`, the usual
    /// names do. Only names are compared, so no ref needs making, which such a disk would refuse.
    #[test]
    fn keeps_default_branch_names_whatever_their_case() {
        let (root, repo) = scratch_repo("default-names");
        let sh = |cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(&repo).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        };
        let head = rev(&repo, "refs/heads/main").unwrap();
        sh("git checkout -q -b develop");
        let kept = |b: &str| delete_branch(&repo, b, &head).unwrap_err();
        assert_eq!(kept("MAIN"), "it's the default branch");
        assert_eq!(kept("Develop"), "it's the branch the repository's HEAD names");
        // `master` is an ordinary name while origin says main is the default.
        sh("git branch master main && git branch ENG-3 main");
        assert_eq!(delete_branch(&repo, "master", &head), Ok(()));

        sh("git remote set-head origin -d");
        assert_eq!(kept("main"), "it's named like a default branch");
        assert_eq!(kept("Master"), "it's named like a default branch");
        assert_eq!(delete_branch(&repo, "ENG-3", &head), Ok(()));
        let _ = std::fs::remove_dir_all(root);
    }

    /// A HEAD that's a link to a named pipe: git reads the link's text as a branch and answers,
    /// but the check must neither follow the link nor wait on the pipe.
    #[test]
    fn never_waits_on_a_head_that_leads_to_a_pipe() {
        use std::os::unix::fs::OpenOptionsExt;
        let (root, repo) = scratch_repo("head-pipe");
        let wt =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-5"), "ENG-5", None, false).unwrap().path;
        let o = git::run_in(&repo, &wt, &["rev-parse", "--absolute-git-dir"], GIT_LIMIT).unwrap();
        let dir = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
        let o = Command::new("sh")
            .arg("-c")
            .arg("mkdir -p refs/heads && mkfifo refs/heads/ENG-5 && rm HEAD && ln -s refs/heads/ENG-5 HEAD")
            .current_dir(&dir)
            .status();
        assert!(o.unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let (r, w) = (repo.clone(), wt.clone());
        std::thread::spawn(crate::store::job(move || {
            let _ = tx.send(own_branch(&r, &w));
        }));
        let read = rx.recv_timeout(Duration::from_secs(20));
        if read.is_err() {
            // Lets a read stuck on the pipe go: a write-open that doesn't wait meets it.
            let mut pipe = std::fs::OpenOptions::new();
            let _ =
                pipe.write(true).custom_flags(libc::O_NONBLOCK).open(dir.join("refs/heads/ENG-5"));
        }
        assert_eq!(read, Ok(None));
        let _ = std::fs::remove_dir_all(root);
    }

    /// A bare repository lists no branch as checked out for itself: the one its HEAD names stays
    /// when a worktree that checked it out goes, named unlike a default branch here so that only
    /// the HEAD guard keeps it.
    #[test]
    fn keeps_the_branch_a_bare_repositorys_head_names() {
        let root = crate::store::scratch::dir().join("wt").join("bare");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let lock = hold(&root);
        let sh = |dir: &Path, cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        sh(&root, "git init -q --bare -b trunk acme.git");
        let repo = root.join("acme.git");
        sh(&repo, "git worktree add -q ../first -b first");
        sh(&root.join("first"), &format!("git {id} commit -q --allow-empty -m one"));
        sh(&repo, "git branch -f trunk first && git worktree add -q ../acme-ENG-9 -b ENG-9 trunk");
        let wt = root.join("acme-ENG-9");
        let trunk = rev(&repo, "refs/heads/trunk").unwrap();
        sh(&wt, "git checkout -q trunk");
        let check = removal_check(&repo, &wt, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("trunk")));
        let done = remove(&repo, &check, None, &lock).unwrap();
        assert!(
            done.ends_with("kept branch trunk: it's the branch the repository's HEAD names"),
            "{done}"
        );
        assert!(!wt.exists());
        assert_eq!(rev(&repo, "refs/heads/trunk").as_deref(), Some(trunk.as_str()));
        let _ = std::fs::remove_dir_all(root);
    }

    /// A reftable repository keeps a stub HEAD file in each git folder: the branch comes from git
    /// there, which has `symbolic-ref --no-recurse` (git 2.45 or newer). Nothing to check on a git
    /// that can't make one.
    #[test]
    fn reads_a_reftable_worktrees_branch_from_git() {
        let root = crate::store::scratch::dir().join("wt").join("reftable");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let init = Command::new("git")
            .args(["init", "-q", "--ref-format=reftable", "-b", "main", "acme"])
            .current_dir(&root)
            .output()
            .unwrap();
        if !init.status.success() {
            let _ = std::fs::remove_dir_all(root);
            return;
        }
        let sh = |dir: &Path, cmd: &str| {
            let o = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).output().unwrap();
            assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        };
        let repo = root.join("acme");
        let id = "-c user.name=t -c user.email=t@example.com";
        sh(&repo, &format!("git {id} commit -q --allow-empty -m one"));
        sh(&repo, "git worktree add -q ../acme-ENG-5 -b ENG-5");
        sh(&repo, "git symbolic-ref refs/heads/ENG-5 refs/heads/main");
        assert_eq!(own_branch(&repo, &root.join("acme-ENG-5")).as_deref(), Some("ENG-5"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// git lists worktrees by real path; a project reached through a symlink must still find
    /// its own.
    #[test]
    fn finds_worktrees_through_a_symlink() {
        let (root, _) = scratch_repo("symlink");
        let lock = hold(&root);
        let link = root.join("projects");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        let repo = link.join("acme-web");
        let folder = folder_path(BESIDE, &repo, "ENG-52");
        assert!(folder.starts_with(&link));
        create(&repo, &folder, "ENG-52", None, false).unwrap();
        assert!(create(&repo, &folder, "ENG-52", None, false).is_ok());
        assert!(
            create(&repo, &folder, "ENG-53", None, false).unwrap_err().contains("already exists")
        );
        let check = removal_check(&repo, &folder, None).unwrap().unwrap();
        assert_eq!((check.safe(), check.branch.as_deref()), (true, Some("ENG-52")));
        remove(&repo, &check, None, &lock).unwrap();
        assert!(!folder.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stacks_on_another_tickets_branch() {
        let (root, repo) = scratch_repo("stack");
        let sh = |dir: &Path, cmd: &str| {
            assert!(
                Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success(),
                "{cmd}"
            );
        };
        let id = "-c user.name=t -c user.email=t@example.com";
        let head =
            |rev: &str| String::from_utf8(git(&repo, &["rev-parse", rev]).unwrap().stdout).unwrap();
        let start = |b: &str| start_point(&repo, b, true);
        let base = create(&repo, &folder_path(BESIDE, &repo, "ENG-51"), "eng-51", None, false)
            .unwrap()
            .path;
        sh(
            &base,
            &format!("git {id} commit -q --allow-empty -m base && git push -q origin eng-51"),
        );

        // Pushed and current: either will do, the local branch is taken.
        assert_eq!(start("eng-51").as_deref(), Some("refs/heads/eng-51"));
        // Commits not pushed yet: the local branch, which has them.
        sh(&base, &format!("git {id} commit -q --allow-empty -m local"));
        assert_eq!(start("eng-51").as_deref(), Some("refs/heads/eng-51"));
        let stacked =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-52"), "eng-52", Some("eng-51"), false)
                .unwrap();
        assert!(stacked.stacked);
        assert_eq!(head("eng-52"), head("eng-51"));
        // Diverged from what's on origin: origin's, which the PR targets.
        sh(
            &root,
            &format!(
                "cd other && git fetch -q && git checkout -q eng-51 && git {id} commit -q --allow-empty -m theirs && git push -q origin eng-51"
            ),
        );
        sh(&repo, "git fetch -q");
        assert_eq!(start("eng-51").as_deref(), Some("refs/remotes/origin/eng-51"));
        // Only on origin, or only local.
        assert_eq!(start("eng-8-remote").as_deref(), Some("refs/remotes/origin/eng-8-remote"));
        assert_eq!(start("eng-7-old").as_deref(), Some("refs/heads/eng-7-old"));
        assert_eq!(start_point(&repo, "eng-8-remote", false), None);

        // A base that's gone everywhere: from the default branch, and not stacked.
        let gone =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-53"), "eng-53", Some("eng-50"), false)
                .unwrap();
        assert!(!gone.stacked && gone.note.unwrap().contains("eng-50 is gone"));
        assert_eq!(head("eng-53"), head("origin/main"));
        // The ticket's own branch exists already: it's checked out, and the base doesn't apply.
        let own =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-7"), "eng-7-old", Some("eng-51"), false)
                .unwrap();
        assert!(!own.stacked);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn starts_from_local_head_when_the_fetch_fails() {
        let (root, repo) = scratch_repo("offline");
        git(&repo, &["remote", "set-url", "origin", "/nonexistent/origin.git"]).unwrap();
        let c =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-52"), "ENG-52", None, false).unwrap();
        let note = c.note.unwrap();
        assert!(note.contains("local HEAD"), "{note}");
        assert!(note.ends_with("'/nonexistent/origin.git' does not appear to be a git repository"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Has `repo`'s fetches from origin run `script` in place of `git-upload-pack`.
    fn upload_pack(root: &Path, repo: &Path, script: &str) {
        let up = root.join("up");
        std::fs::write(&up, format!("#!/bin/sh\n{script}\nexec git-upload-pack \"$@\"\n")).unwrap();
        std::fs::set_permissions(&up, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let up = up.to_string_lossy();
        assert!(ok(&git(repo, &["config", "remote.origin.uploadpack", &up])));
    }

    /// Fetches at the same moment fail on each other's lock of `origin/main`: tickets added
    /// together once started from the local HEAD for that.
    #[test]
    fn worktrees_made_together_all_start_from_the_latest_main() {
        let (root, repo) = scratch_repo("together");
        // Long enough for all of them to ask at once. Only taskman's own fetches are noted, by the
        // command: a tool that follows every git on the machine can fetch here too.
        let note = "case \"$(ps -o args= -p $PPID)\" in *' fetch --quiet '*) \
                    echo >> \"${0%/*}/fetches\";; esac; sleep 1";
        upload_pack(&root, &repo, note);
        std::fs::write(root.join("fetches"), "").unwrap();
        let latest = rev(&root.join("other"), "HEAD").unwrap();
        let keys = ["ENG-1", "ENG-2", "ENG-3", "ENG-4"];
        let start = std::sync::Barrier::new(keys.len());
        let made: Vec<Created> = std::thread::scope(|s| {
            let making = keys.map(|key| {
                let (start, repo) = (&start, &repo);
                s.spawn(move || {
                    let folder = folder_path(BESIDE, repo, key);
                    start.wait();
                    create(repo, &folder, key, None, false).unwrap()
                })
            });
            making.into_iter().map(|t| t.join().unwrap()).collect()
        });
        for c in made {
            assert_eq!(c.note, None, "{}", c.branch);
            assert_eq!(rev(&c.path, "HEAD"), Some(latest.clone()), "{}", c.branch);
        }
        // Those that waited share a fetch, so an origin that doesn't answer isn't waited for once a
        // ticket. How many depends on how busy the machine is.
        let fetches = std::fs::read_to_string(root.join("fetches")).unwrap().lines().count();
        assert!(fetches < keys.len(), "{fetches} fetches");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A fetch of a session's own can hold the lock too.
    #[test]
    fn a_fetch_that_meets_anothers_lock_is_tried_again() {
        let (root, repo) = scratch_repo("locked-ref");
        let lock = repo.join(".git/refs/remotes/origin/main.lock");
        let lock = lock.display();
        // The other fetch has the lock during the first try, and is done by the second.
        let script = format!(
            "if [ -e \"$0.ran\" ]; then rm -f '{lock}'; else touch \"$0.ran\" '{lock}'; fi"
        );
        upload_pack(&root, &repo, &script);
        let c =
            create(&repo, &folder_path(BESIDE, &repo, "ENG-52"), "ENG-52", None, false).unwrap();
        assert_eq!(c.note, None);
        assert_eq!(rev(&c.path, "HEAD"), rev(&root.join("other"), "HEAD"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_failed_fetch_says_what_to_do() {
        let ssh = |first: &str| {
            format!(
                "{first}git@github.com: Permission denied (publickey).\n\
                 fatal: Could not read from remote repository.\n\n\
                 Please make sure you have the correct access rights\nand the repository exists.\n"
            )
        };
        let passphrase = ssh("Enter passphrase for key '/home/tester/.ssh/id_ed25519': ");
        assert!(fetch_error(&passphrase).contains("ssh-agent with ssh-add"));
        assert!(fetch_error(&ssh("")).contains("ssh refused your key"));
        let host = "Host key verification failed.\nfatal: Could not read from remote repository.\n";
        assert!(fetch_error(host).contains("run git fetch in a terminal"));
        let login = "fatal: could not read Username for 'https://github.com': terminal prompts \
                     disabled\n";
        assert!(fetch_error(login).contains("gh auth setup-git"));
        let other = "remote: Not here\nfatal: repository 'https://example.com/x/' not found\n";
        assert_eq!(fetch_error(other), "repository 'https://example.com/x/' not found");
        assert_eq!(fetch_error(""), "git fetch failed");
    }

    #[test]
    fn checks_formats() {
        for f in BRANCH_PRESETS {
            assert!(check_format(f).is_ok(), "{f}");
        }
        assert!(check_format("feature/{slug}").is_err());
        assert!(check_format("{KEY}-{title}").unwrap_err().contains("{title}"));
        assert!(check_format("{repo}-{KEY}").unwrap_err().contains("{repo}"));
    }

    /// A ticket key, as `ticket_key::parse` accepts it, in any case.
    fn key() -> impl Strategy<Value = String> {
        "[A-Za-z][A-Za-z0-9_]{0,6}-[0-9]{1,5}"
    }

    proptest! {
        // Each case runs git.
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn branch_names_are_valid_for_git(
            format in prop::sample::select(vec![BRANCH_PRESETS[0], BRANCH_PRESETS[1], BRANCH_PRESETS[2], "{key}", "fix/{key}-{slug}"]),
            provider in prop::sample::select(vec![None, Some(Provider::Jira), Some(Provider::Linear), Some(Provider::Local)]),
            key in key(),
            title in "(\\PC|[ ./:~^?*\\[\\\\@{}-]){0,80}",
        ) {
            // Without the tracker's own branch name, which git checks when the worktree is made.
            let name = branch_name(format, provider, &key, &title, "");
            let ok = Command::new("git").args(["check-ref-format", "--branch", &name]).output().unwrap().status.success();
            prop_assert!(ok, "{name:?} from {title:?}");
            prop_assert!(name.contains(&key.to_uppercase()) || name.contains(&key.to_lowercase()), "{name:?}");
        }

        #[test]
        fn a_fetch_error_is_one_line(stderr in "(\\PC|\n){0,200}") {
            let why = fetch_error(&stderr);
            prop_assert!(!why.is_empty() && !why.contains('\n'), "{why:?}");
        }

        #[test]
        fn slugs_are_short_lowercase_words(title in "\\PC{0,120}") {
            let s = slug(&title);
            prop_assert!(s.len() <= 50, "{s:?}");
            prop_assert!(s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'), "{s:?}");
            prop_assert!(!s.starts_with('-') && !s.ends_with('-') && !s.contains("--"), "{s:?}");
        }

        #[test]
        fn folders_stay_where_their_format_says(repo in "[a-z][a-z0-9._-]{0,15}", key in key()) {
            let repo = Path::new("/src").join(repo);
            let key_upper = key.to_uppercase();
            let beside = folder_path(BESIDE, &repo, &key);
            prop_assert_eq!(beside.parent(), Some(Path::new("/src")));
            prop_assert_eq!(beside.file_name().unwrap().to_string_lossy(), format!("{}-{key_upper}", repo.file_name().unwrap().to_string_lossy()));
            prop_assert_eq!(folder_path(INSIDE, &repo, &key), repo.join(".claude/worktrees").join(&key_upper));
        }
    }
}
