//! Running git: every call goes through `proc::run`, so a git stuck on a lock or an unreachable
//! remote gives up at its caller's limit. Each call names its git folders outright (`pinned`), so
//! a pointer file a session can write never decides which configuration or hooks git reads.

use crate::proc;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

/// The variables that say where a repository is, which a git taskman runs never inherits: its
/// folders are named by `pinned`, or found by git from the folder it runs in.
const LOCATION_VARS: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
];

/// `git -C dir`, for a call that needs more than [`run`] gives it (an environment, stdin, a lock
/// shared with it). `dir` is a repository's main checkout, or a folder that isn't a worktree;
/// a linked worktree is [`command_in`]'s.
pub fn command(dir: &Path) -> Command {
    command_in(dir, dir)
}

/// `git -C dir` for `dir`, the main checkout of the repository at `repo` or one of its linked
/// worktrees, with the git folders named outright (`pinned`).
pub fn command_in(repo: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    // Without the locks git takes only to save work for later, as `git status` writing back the
    // index it refreshed: one stopped at quit, or at its limit, can't leave a `.lock` behind that
    // fails the next commit there, and one still running can't fail the session's commit meanwhile.
    cmd.arg("-C").arg(dir).env("GIT_OPTIONAL_LOCKS", "0");
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    if let Some((git_dir, common)) = pinned(repo, dir) {
        cmd.env("GIT_DIR", git_dir).env("GIT_COMMON_DIR", common).env("GIT_WORK_TREE", dir);
    }
    cmd
}

/// `git -C dir args`, given up after `limit`.
pub fn run(dir: &Path, args: &[&str], limit: Duration) -> io::Result<Output> {
    proc::run(command(dir).args(args), limit)
}

/// [`run`] in `dir`, `repo`'s main checkout or one of its worktrees.
pub fn run_in(repo: &Path, dir: &Path, args: &[&str], limit: Duration) -> io::Result<Output> {
    proc::run(command_in(repo, dir).args(args), limit)
}

/// The git folder and the common git folder for `dir`, when `repo` is a repository whose git
/// folder is a folder in it (`.git`): that one for the main checkout; for a linked worktree, its
/// record in `.git/worktrees/`, found by the record's `gitdir` naming the worktree. Never read from
/// the worktree's `.git` file or a `commondir` file: in a sandboxed session's reach, the main
/// checkout's `.git` can hold a `commondir` it wrote, naming a folder whose configuration git would
/// read, and run commands from (`core.fsmonitor`, `uploadpack`, `core.sshCommand`). None leaves git
/// to find them: a repository whose `.git` is a file, or a folder that is neither.
fn pinned(repo: &Path, dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let common = repo.join(".git");
    if !common.is_dir() {
        return None;
    }
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let here = real(dir)?;
    if real(repo).as_ref() == Some(&here) {
        return Some((common.clone(), common));
    }
    let records = std::fs::read_dir(common.join("worktrees")).ok()?;
    records.flatten().map(|e| e.path()).find_map(|record| {
        let named = std::fs::read_to_string(record.join("gitdir")).ok()?;
        let named = record.join(named.trim());
        (real(named.parent()?)? == here).then(|| (record, common.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `git status` refreshes the index and, left to itself, writes it back under `index.lock`:
    /// one stopped there leaves the lock, which fails the session's next commit. taskman's git
    /// takes no such lock, so the index stays as it was.
    #[test]
    fn a_status_never_writes_the_index_back() {
        let dir = std::env::temp_dir().join(format!("taskman-git-locks-{}", std::process::id()));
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

    /// Points the git folder of the repository at `repo` (its main checkout's `.git`) at a common
    /// folder made beside it, as a sandboxed session can by writing `.git/commondir`: the same
    /// objects and refs, with a configuration whose file monitor, remote and ssh command each
    /// leave a mark in `marks`. Git that follows the pointer runs them.
    pub fn redirect(repo: &Path, marks: &Path) {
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
             [remote \"origin\"]\n\turl = {origin}\n\
             \tfetch = +refs/heads/*:refs/remotes/origin/*\n\
             \tuploadpack = touch '{marks}/ran-redirected-upload-pack'; git-upload-pack\n"
        );
        std::fs::write(fake.join("config"), config).unwrap();
        std::fs::write(git.join("commondir"), format!("{}\n", fake.display())).unwrap();
    }

    /// Runs git in the main checkout at `repo` as a user would, following its pointer files:
    /// what a test of taskman's own calls checks `redirect` against.
    pub fn follow(repo: &Path) {
        for args in [&["status", "--porcelain"][..], &["fetch", "--quiet", "origin"]] {
            let _ = Command::new("git").arg("-C").arg(repo).args(args).output();
        }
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
