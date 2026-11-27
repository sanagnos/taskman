//! Running git: every call goes through `proc::run`, so a git stuck on a lock or an unreachable
//! remote gives up at its caller's limit.

use crate::proc;
use std::io;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

/// `git -C dir`, for a call that needs more than [`run`] gives it (an environment, stdin, a lock
/// shared with it).
pub fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    // Without the locks git takes only to save work for later, as `git status` writing back the
    // index it refreshed: one stopped at quit, or at its limit, can't leave a `.lock` behind that
    // fails the next commit there, and one still running can't fail the session's commit meanwhile.
    cmd.arg("-C").arg(dir).env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

/// `git -C dir args`, given up after `limit`.
pub fn run(dir: &Path, args: &[&str], limit: Duration) -> io::Result<Output> {
    proc::run(command(dir).args(args), limit)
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
