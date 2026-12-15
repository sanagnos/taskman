//! The project's "Also readable" folders, judged in full as a sandboxed session starts, by what
//! each leads to: the project settings take one by what its text says (`sandbox::readable`), and a
//! link can lead anywhere. Pure: where each leads is looked at once, by the preflight's thread
//! (`Seen`).

use super::env::Seen;
use std::path::{Path, PathBuf};

/// What no sandboxed session is given to read, whatever a project lists.
pub struct Kept<'a> {
    /// The home folder: one that holds it holds everything the sandbox is there to hide.
    pub home: &'a Path,
    /// taskman's own folders and files (`hook::Guarded`), the CLIs' own (`Cli::home`), which hold
    /// their logins, and the temporary folders Claude sessions share (`shared_temps`), which hold
    /// unsandboxed sessions' files.
    pub own: &'a [PathBuf],
    /// The project's checkout, its other tickets' worktrees and every clone's folder: a session
    /// works in a clone of its own and reads no other copy.
    pub repos: &'a [PathBuf],
    /// The folders Windows drives are mounted on (`sandbox::drives`).
    pub drives: &'a [PathBuf],
}

/// Folder `path` ("Also readable", as `sandbox::readable` made it from the text) as a sandboxed
/// session may be given it: Ok(Some) with where it leads, Ok(None) when it isn't there (it holds
/// nothing, so it's left out), and Err saying why it refuses the start.
pub fn judge(path: &Path, seen: &Seen, kept: &Kept) -> Result<Option<PathBuf>, String> {
    let shown = crate::untrusted::path(path);
    let Some(real) = seen.real(path) else { return Ok(None) };
    let forms = |p: &Path| -> Vec<PathBuf> {
        let mut out = vec![p.to_path_buf()];
        out.extend(seen.real(p).filter(|r| *r != p).map(Path::to_path_buf));
        out
    };
    let mine = forms(path);
    let meets = |folders: &[PathBuf]| {
        let theirs: Vec<PathBuf> = folders.iter().flat_map(|f| forms(f)).collect();
        mine.iter().any(|p| theirs.iter().any(|f| p.starts_with(f) || f.starts_with(p)))
    };
    let said = |why: &str| Err(format!("Also readable: {shown} {why}"));
    if [path, real].iter().any(|p| p.to_str().is_none_or(|s| s.contains(super::PATTERN))) {
        return said(
            "leads to a path with a character the sandbox can't be given (* ? [ ] { } \\ or a \
             line break): name another folder",
        );
    }
    if forms(kept.home).iter().any(|h| mine.iter().any(|p| h.starts_with(p))) {
        return said("holds your home folder, which the sandbox hides: name a folder inside it");
    }
    if meets(kept.own) {
        return said(
            "holds or is inside taskman's or a CLI's own files, or the sessions' temporary \
             folders, which no session is given: name another folder",
        );
    }
    if meets(kept.repos) {
        return said(
            "is, holds or is inside the project's checkout, another ticket's worktree or a \
             session's clone: a sandboxed session reads only its own clone",
        );
    }
    if kept.drives.iter().any(|d| path.starts_with(d)) && real != path {
        return said(
            "is in the Windows drives' folder and leads elsewhere through a link: name the folder \
             it leads to",
        );
    }
    Ok(Some(real.to_path_buf()))
}

/// The temporary folders Claude sessions of user `uid` share, given the environment `env` the
/// TUI's unsandboxed sessions inherit: `claude-<uid>` in `/tmp`, in `TMPDIR` and in
/// `CLAUDE_CODE_TMPDIR`, each where it's absolute. Their background commands' output is there.
pub fn shared_temps(env: &[(std::ffi::OsString, std::ffi::OsString)], uid: u32) -> Vec<PathBuf> {
    let name = format!("claude-{uid}");
    let mut out = vec![Path::new("/tmp").join(&name)];
    for var in ["TMPDIR", "CLAUDE_CODE_TMPDIR"] {
        let tmp = env.iter().find(|(k, _)| k == var).map(|(_, v)| PathBuf::from(v));
        if let Some(t) = tmp.filter(|t| t.is_absolute()).map(|t| t.join(&name))
            && !out.contains(&t)
        {
            out.push(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judged(path: &str) -> Result<Option<String>, String> {
        let p = |s: &str| PathBuf::from(s);
        let there = |s: &str| (p(s), Some(p(s)));
        let seen = Seen::from([
            there("/home/u"),
            there("/home/u/notes"),
            there("/home/u/.claude"),
            there("/home/u/repo"),
            there("/home/u/repo/docs"),
            there("/home/u/clones/eng-52"),
            there("/wt"),
            there("/wt/acme-ENG-9"),
            there("/wt/acme-ENG-9/src"),
            there("/srv/cache"),
            there("/"),
            there("/mnt/c"),
            there("/mnt/c/notes"),
            there("/srv/a*b"),
            (p("/home/u/to-repo"), Some(p("/home/u/repo/docs"))),
            (p("/home/u/to-home"), Some(p("/home"))),
            (p("/home/u/to-state"), Some(p("/home/u/.local/state/taskman/x"))),
            (p("/mnt/c/link"), Some(p("/home/u/notes"))),
            (p("/srv/to-pattern"), Some(p("/srv/a*b"))),
            (p("/home/u/gone"), None),
        ]);
        let own = [p("/home/u/.local/state/taskman"), p("/home/u/.claude")];
        let repos = [p("/home/u/repo"), p("/home/u/clones/eng-52"), p("/wt/acme-ENG-9")];
        let drives = [p("/mnt/c")];
        let kept = Kept { home: Path::new("/home/u"), own: &own, repos: &repos, drives: &drives };
        let got = judge(Path::new(path), &seen, &kept)?;
        Ok(got.map(|g| g.display().to_string()))
    }

    #[test]
    fn a_folder_is_given_where_it_leads_and_left_out_when_it_isnt_there() {
        assert_eq!(judged("/home/u/notes"), Ok(Some("/home/u/notes".into())));
        assert_eq!(judged("/srv/cache"), Ok(Some("/srv/cache".into())));
        assert_eq!(judged("/mnt/c/notes"), Ok(Some("/mnt/c/notes".into())));
        assert_eq!(judged("/home/u/gone"), Ok(None));
    }

    #[test]
    fn a_folder_that_leads_to_what_no_session_is_given_refuses() {
        for (path, why) in [
            ("/home/u", "holds your home folder"),
            ("/", "holds your home folder"),
            ("/home/u/to-home", "holds your home folder"),
            ("/home/u/.claude", "own files"),
            ("/home/u/to-state", "own files"),
            ("/home/u/repo", "a session's clone"),
            ("/home/u/repo/docs", "a session's clone"),
            ("/home/u/to-repo", "a session's clone"),
            ("/home/u/clones/eng-52", "a session's clone"),
            ("/wt", "another ticket's worktree"),
            ("/wt/acme-ENG-9/src", "another ticket's worktree"),
            ("/mnt/c/link", "leads elsewhere through a link"),
            ("/srv/to-pattern", "a character the sandbox can't be given"),
        ] {
            let got = judged(path).unwrap_err();
            assert!(got.starts_with(&format!("Also readable: {path} ")), "{got}");
            assert!(got.contains(why), "{path}: {got}");
        }
    }

    /// The shared temporary folders: `/tmp`'s, and those `TMPDIR` and `CLAUDE_CODE_TMPDIR` name
    /// when absolute, once each.
    #[test]
    fn the_shared_temporary_folders() {
        let env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
            [("TMPDIR", "/var/tmp"), ("CLAUDE_CODE_TMPDIR", "relative"), ("HOME", "/home/u")]
                .map(|(k, v)| (k.into(), v.into()))
                .to_vec();
        let want: Vec<PathBuf> = ["/tmp/claude-7", "/var/tmp/claude-7"].map(PathBuf::from).to_vec();
        assert_eq!(shared_temps(&env, 7), want);
        let env = [("TMPDIR".into(), "/tmp".into())];
        assert_eq!(shared_temps(&env, 7), [PathBuf::from("/tmp/claude-7")]);
    }
}
