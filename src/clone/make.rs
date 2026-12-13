//! The steps that make a clone, each run by the Cloning worker off the UI thread and reported
//! back, and what undoes them when one fails. The folder's own steps are `folder`'s. Everything
//! runs as a host command for the session (`jail::Host`): a cleared environment, the state folder
//! as its working folder, git by its absolute path.

use super::Record;
use crate::jail::Host;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

/// How long a ref update or a look at one may take.
const GIT_LIMIT: Duration = Duration::from_secs(30);

/// How long building a clone may take: a fetch of the whole repository.
const CLONE_LIMIT: Duration = Duration::from_secs(30 * 60);

/// git in the user's repository at `repo`, as a host command, for every ref taskman reads or
/// changes there for a clone: none of the repository's hooks, no configuration of the user's or
/// the system's (where a trace target would open a file or socket git hands its children), and
/// never with a clone as the repository (`super::allowed`).
fn user_git(host: &Host, repo: &Path) -> Result<Command, String> {
    super::allowed(repo, repo).map_err(|e| e.to_string())?;
    let mut cmd = host.own_git();
    cmd.arg("-C").arg(repo).args(["-c", "core.hooksPath=/dev/null"]);
    Ok(cmd)
}

fn ran(cmd: &mut Command, input: Option<String>, limit: Duration) -> Result<Output, String> {
    let out = match input {
        Some(i) => crate::proc::run_with_input(cmd, i.into_bytes(), limit),
        None => crate::proc::run(cmd, limit),
    };
    out.map_err(|e| format!("could not run git: {e}"))
}

fn said(o: &Output) -> String {
    crate::untrusted::line(String::from_utf8_lossy(&o.stderr).trim()).to_string()
}

/// The commit `rev` names in the user's repository, if any.
fn commit(host: &Host, repo: &Path, rev: &str) -> Result<Option<String>, String> {
    let mut cmd = user_git(host, repo)?;
    cmd.args(["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]);
    let o = ran(&mut cmd, None, GIT_LIMIT)?;
    Ok(o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()))
}

/// Makes the record's branch at its `start`, with its `set` ref beside it, in one transaction:
/// both or neither. A branch that's there already is the user's, used as it is, unless its `set`
/// ref says this record made it on an earlier try. The commit the clone starts at, which the
/// caller saves as `start`.
pub fn branch(host: &Host, repo: &Path, record: &Record) -> Result<String, String> {
    let start = record.start.as_deref().ok_or("the clone's starting commit wasn't saved")?;
    let heads = format!("refs/heads/{}", record.branch);
    let set = record.reference("set");
    let mut cmd = user_git(host, repo)?;
    cmd.args(["update-ref", "--stdin"]);
    let txn = format!("start\ncreate {heads} {start}\ncreate {set} {start}\nprepare\ncommit\n");
    let o = ran(&mut cmd, Some(txn), GIT_LIMIT)?;
    if o.status.success() {
        return Ok(start.to_string());
    }
    match (commit(host, repo, &heads)?, commit(host, repo, &set)?) {
        // The user's branch, or this record's from an earlier try: as it is now.
        (Some(tip), _) => Ok(tip),
        (None, Some(_)) => Err(format!(
            "{} was made for this ticket and then deleted; taskman doesn't make it again. Its \
             start is at {set}",
            record.branch
        )),
        (None, None) => Err(format!("couldn't make the branch {}: {}", record.branch, said(&o))),
    }
}

/// Deletes the record's branch and its `set` ref together, in one transaction, only when the
/// `set` ref is there (this record made the branch) and both are still at `start`: a branch
/// that's moved holds someone's work, and stays.
pub fn undo_branch(host: &Host, repo: &Path, record: &Record) -> Result<(), String> {
    let Some(start) = record.start.as_deref() else { return Ok(()) };
    let heads = format!("refs/heads/{}", record.branch);
    let set = record.reference("set");
    let at = |r: &str| commit(host, repo, r).map(|c| c.as_deref() == Some(start));
    if !at(&set)? || !at(&heads)? {
        return Ok(());
    }
    let mut cmd = user_git(host, repo)?;
    cmd.args(["update-ref", "--stdin"]);
    let txn = format!("start\ndelete {heads} {start}\ndelete {set} {start}\nprepare\ncommit\n");
    let o = ran(&mut cmd, Some(txn), GIT_LIMIT)?;
    if o.status.success() {
        Ok(())
    } else {
        Err(format!("couldn't delete the branch {}: {}", record.branch, said(&o)))
    }
}

/// The user's repository as a clone's origin: its git folder when that's a folder, else the
/// checkout, whose `.git` file git follows.
fn source(repo: &Path) -> PathBuf {
    let dot_git = repo.join(".git");
    if std::fs::symlink_metadata(&dot_git).is_ok_and(|m| m.is_dir()) {
        dot_git
    } else {
        repo.into()
    }
}

/// Builds the clone in the folder `folder::make` made, as `git clone` would but in place: `init`
/// into the prepared `.git`, origin set to the user's repository (its branches as `origin/*`, and
/// its copy of its remote's as `upstream/*`, which the session updates with `git fetch origin`),
/// the fetch, and the record's branch checked out to track origin's. With no configuration of the
/// user's or the system's, none of the repository's hooks or filters, and every object checked as
/// it comes. It's the only git that ever runs there on the host, before any session has.
pub fn repository(host: &Host, repo: &Path, record: &Record) -> Result<(), String> {
    let clone = &record.real;
    let git = || {
        let mut cmd = host.own_git();
        cmd.args(["-c", "core.hooksPath=/dev/null", "-c", "transfer.fsckObjects=true"]);
        cmd.args(["-c", "fetch.recurseSubmodules=false", "-c", "submodule.recurse=false"]);
        cmd.arg("-C").arg(clone);
        cmd
    };
    let run = |cmd: &mut Command, limit: Duration, what: &str| -> Result<(), String> {
        match crate::proc::run(cmd, limit) {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(format!("{what} failed: {}", said(&o))),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                Err(format!("{what} took over {} minutes", limit.as_secs().div_ceil(60)))
            }
            Err(e) => Err(format!("could not run git: {e}")),
        }
    };
    run(git().args(["init", "-q", "--template="]), GIT_LIMIT, "git init")?;
    run(git().args(["remote", "add", "origin"]).arg(source(repo)), GIT_LIMIT, "git remote")?;
    let upstream = "+refs/remotes/origin/*:refs/remotes/upstream/*";
    run(git().args(["config", "--add", "remote.origin.fetch", upstream]), GIT_LIMIT, "git config")?;
    let mut fetch = git();
    fetch.args(["fetch", "-q", "--no-recurse-submodules", "origin"]);
    run(&mut fetch, CLONE_LIMIT, "fetching the repository into the clone")?;
    let b = &record.branch;
    let tracked = format!("refs/remotes/origin/{b}");
    run(
        git().args(["checkout", "-q", "--no-recurse-submodules", "--track", "-b", b, &tracked]),
        CLONE_LIMIT,
        "checking out the clone",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clone::{Stage, folder};

    /// A host for git alone: this machine's git, the test's state folder.
    fn host() -> Host {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let git = crate::sandbox::resolve("git", &path).expect("git");
        let programs = crate::jail::Programs { git, bwrap: "/bin/sh".into() };
        Host { programs, state: crate::store::state_dir(), home: "/home/tester".into() }
    }

    fn git(host: &Host, dir: &Path, args: &[&str]) -> String {
        let mut cmd = host.own_git();
        cmd.arg("-C").arg(dir).args(args);
        cmd.env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@e");
        cmd.env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@e");
        let o = crate::proc::run(&mut cmd, Duration::from_secs(20)).unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    /// A user's repository at `name` with a commit on main, and a Cloning record for a clone of
    /// it beside it on `eng-52`, starting at main's commit.
    fn setup(name: &str) -> (Host, PathBuf, Record) {
        let host = host();
        let root = crate::store::state_dir().join("clone-make").join(name);
        let repo = root.join("acme");
        std::fs::create_dir_all(&repo).unwrap();
        git(&host, &repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("README"), "acme").unwrap();
        git(&host, &repo, &["add", "README"]);
        git(&host, &repo, &["commit", "-q", "-m", "first"]);
        let mut r = crate::clone::tests::record(Stage::Cloning);
        r.path = root.join("clone");
        r.real = std::fs::canonicalize(&root).unwrap().join("clone");
        r.identity = None;
        r.owner.repo = repo.clone();
        r.start = Some(git(&host, &repo, &["rev-parse", "main"]));
        (host, repo, r)
    }

    /// A new branch is made with its `set` ref, and undone with it while both are where they
    /// were made; a branch that's moved, or the user's own, stays.
    #[test]
    fn makes_and_undoes_the_branch_with_its_set_ref() {
        let (host, repo, r) = setup("branch");
        let start = r.start.clone().unwrap();
        assert_eq!(branch(&host, &repo, &r), Ok(start.clone()));
        assert_eq!(git(&host, &repo, &["rev-parse", "eng-52"]), start);
        assert_eq!(git(&host, &repo, &["rev-parse", &r.reference("set")]), start);
        // Again, as after a crash: the set ref says it's this record's, at its tip.
        assert_eq!(branch(&host, &repo, &r), Ok(start.clone()));
        assert_eq!(undo_branch(&host, &repo, &r), Ok(()));
        let refs = git(&host, &repo, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(refs, "refs/heads/main");
        // The user's own branch is used at its tip, and never undone.
        git(&host, &repo, &["commit", "-q", "--allow-empty", "-m", "second"]);
        git(&host, &repo, &["branch", "eng-52", "main"]);
        let tip = git(&host, &repo, &["rev-parse", "main"]);
        assert_eq!(branch(&host, &repo, &r), Ok(tip.clone()));
        assert_eq!(
            undo_branch(&host, &repo, &Record { start: Some(tip.clone()), ..r.clone() }),
            Ok(())
        );
        assert_eq!(git(&host, &repo, &["rev-parse", "eng-52"]), tip);
    }

    /// A branch this record made that has moved since keeps its work: it isn't undone. One
    /// deleted after it was made isn't made again.
    #[test]
    fn leaves_a_moved_branch_and_doesnt_remake_a_deleted_one() {
        let (host, repo, r) = setup("moved");
        branch(&host, &repo, &r).unwrap();
        git(&host, &repo, &["checkout", "-q", "eng-52"]);
        git(&host, &repo, &["commit", "-q", "--allow-empty", "-m", "work"]);
        git(&host, &repo, &["checkout", "-q", "main"]);
        assert_eq!(undo_branch(&host, &repo, &r), Ok(()));
        assert!(git(&host, &repo, &["branch", "--list", "eng-52"]).contains("eng-52"));
        git(&host, &repo, &["branch", "-D", "-q", "eng-52"]);
        assert!(branch(&host, &repo, &r).unwrap_err().contains("deleted"));
    }

    /// The clone is built in the folder taskman made, on its branch tracking the user's, with
    /// origin's branches as upstream's, and runs none of the user's repository's hooks.
    #[test]
    fn builds_the_clone_in_place() {
        let (host, repo, mut r) = setup("build");
        git(&host, &repo, &["update-ref", "refs/remotes/origin/main", "main"]);
        branch(&host, &repo, &r).unwrap();
        let marker = repo.parent().unwrap().join("hook-ran");
        let hook = repo.join(".git/hooks/post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        repository(&host, &repo, &r).unwrap();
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
        assert!(!marker.exists(), "a hook of the user's repository ran");
        assert!(r.path.join(".git").join(crate::clone::TOKEN_FILE).exists());
        assert_eq!(folder::delete(&r, folder::At::Path, true), Ok(()));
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
        branch(&host, &repo, &r).unwrap();
        r.identity = Some(folder::make(&r).unwrap());
        repository(&host, &repo, &r).unwrap();
        undo_branch(&host, &repo, &r).unwrap();
        assert!(!trace.exists(), "a git read the user's configuration");
        assert_eq!(folder::delete(&r, folder::At::Path, true), Ok(()));
    }

    /// A clone that fails to build says why; what it made is the caller's to delete.
    #[test]
    fn a_failed_build_says_why() {
        let (host, repo, mut r) = setup("fail");
        r.identity = Some(folder::make(&r).unwrap());
        // No branch made: there's nothing to check out.
        let why = repository(&host, &repo, &r).unwrap_err();
        assert!(why.contains("checking out the clone failed"), "{why}");
        assert_eq!(folder::delete(&r, folder::At::Path, true), Ok(()));
    }
}
