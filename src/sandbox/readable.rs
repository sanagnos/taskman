//! The project's "Also readable" folders, judged in full as a sandboxed session starts, by what
//! each leads to: the project settings take one by what its text says (`sandbox::readable`), and a
//! link can lead anywhere. Pure: where each leads is looked at once, by the preflight's thread
//! (`Seen`).

use super::env::Seen;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What no sandboxed session is given to read, whatever a project lists.
pub struct Kept<'a> {
    /// The home folder: one that holds it holds everything the sandbox is there to hide.
    pub home: &'a Path,
    /// taskman's own folders and files (`hook::Guarded`), the CLIs' own (`Cli::home`), which hold
    /// their logins, and the temporary folders Claude sessions share (`shared_temps`), which hold
    /// unsandboxed sessions' files.
    pub own: &'a [PathBuf],
    /// Every project's checkout, every other ticket's worktree and every clone's folder: a
    /// session works in a clone of its own and reads no other copy, nor another project's.
    pub repos: &'a [PathBuf],
    /// The other projects, by name and checkout, among `repos`: named when a folder meets one.
    pub projects: &'a [(String, PathBuf)],
    /// Every project's git folders, by the project's name, its own named "": a linked worktree's
    /// can be anywhere, and hold its objects, refs and config.
    pub gits: &'a [(String, PathBuf)],
    /// The folders Windows drives are mounted on (`sandbox::drives`).
    pub drives: &'a [PathBuf],
    /// Where the user's unix sockets are (`socket_places`): a program that can connect to one
    /// runs commands outside the sandbox (`tmux new-window`, `systemd-run --user`), and a
    /// read-only folder lets it connect all the same.
    pub sockets: &'a [PathBuf],
}

/// Why a folder can't be shown to a sandboxed session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// It leads to a path with a character the sandbox's patterns would take as one.
    Pattern,
    /// It holds the home folder.
    Home,
    /// It holds or is inside taskman's or a CLI's own files, or the shared temporary folders.
    Own,
    /// It is, holds or is inside another project's checkout (`Kept::projects`, by index).
    Project(usize),
    /// It is, holds or is inside a project's git folder (`Kept::gits`, by index).
    Git(usize),
    /// It is, holds or is inside a checkout, worktree or clone.
    Repos,
    /// It holds or is inside a place the user's unix sockets are.
    Sockets,
    /// It's in the Windows drives' folder and leads elsewhere.
    Drive,
}

/// Folder `path` as a sandboxed session may be given it: Ok(Some) with where it leads, Ok(None)
/// when it isn't there, and Err with why it can't be.
fn judged(path: &Path, seen: &Seen, kept: &Kept) -> Result<Option<PathBuf>, Why> {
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
    if [path, real].iter().any(|p| p.to_str().is_none_or(|s| s.contains(super::PATTERN))) {
        return Err(Why::Pattern);
    }
    if forms(kept.home).iter().any(|h| mine.iter().any(|p| h.starts_with(p))) {
        return Err(Why::Home);
    }
    if meets(kept.own) {
        return Err(Why::Own);
    }
    if let Some(n) = kept.projects.iter().position(|(_, p)| meets(std::slice::from_ref(p))) {
        return Err(Why::Project(n));
    }
    if let Some(n) = kept.gits.iter().position(|(_, g)| meets(std::slice::from_ref(g))) {
        return Err(Why::Git(n));
    }
    if meets(kept.repos) {
        return Err(Why::Repos);
    }
    if meets(kept.sockets) {
        return Err(Why::Sockets);
    }
    if kept.drives.iter().any(|d| path.starts_with(d)) && real != path {
        return Err(Why::Drive);
    }
    Ok(Some(real.to_path_buf()))
}

/// Folder `path` ("Also readable", as `sandbox::readable` made it from the text) as a sandboxed
/// session may be given it: Ok(Some) with where it leads, Ok(None) when it isn't there (it holds
/// nothing, so it's left out), and Err saying why it refuses the start.
pub fn judge(path: &Path, seen: &Seen, kept: &Kept) -> Result<Option<PathBuf>, String> {
    let shown = crate::untrusted::path(path);
    judged(path, seen, kept).map_err(|why| {
        if let Why::Project(n) = why {
            return format!(
                "Also readable: {shown} is, holds or is inside {}, which a sandboxed session \
                 doesn't read: remove it from Also readable, or move that project elsewhere",
                project(&kept.projects[n])
            );
        }
        if let Why::Git(n) = why {
            return format!(
                "Also readable: {shown} is, holds or is inside {}, which a sandboxed session \
                 doesn't read: remove it from Also readable",
                git(&kept.gits[n])
            );
        }
        let why = match why {
            Why::Project(_) | Why::Git(_) => unreachable!(),
            Why::Pattern => {
                "leads to a path with a character the sandbox can't be given (* ? [ ] { } \\ or a \
                 line break): name another folder"
            }
            Why::Home => "holds your home folder, which the sandbox hides: name a folder inside it",
            Why::Own => {
                "holds or is inside taskman's or a CLI's own files, or the sessions' temporary \
                 folders, which no session is given: remove it from Also readable"
            }
            Why::Repos => {
                "is, holds or is inside a project's checkout, another ticket's worktree or a \
                 session's clone, as a sandboxed session reads only its own clone: remove it from \
                 Also readable"
            }
            Why::Sockets => {
                "holds or is inside a folder of your unix sockets (tmux's, the user bus's, an ssh \
                 agent's), through which a program runs commands outside the sandbox: name \
                 another folder"
            }
            Why::Drive => {
                "is in the Windows drives' folder and leads elsewhere through a link: name the \
                 folder it leads to"
            }
        };
        format!("Also readable: {shown} {why}")
    })
}

/// A toolchain folder the cage shows when it's there (`cage::toolchains`), judged as "Also
/// readable" is: Ok(Some) with where it leads, Ok(None) when it isn't there, and Err with why it's
/// left out. Never a refusal: the user didn't name it, so it's left out, and said.
pub fn toolchain(path: &Path, seen: &Seen, kept: &Kept) -> Result<Option<PathBuf>, String> {
    judged(path, seen, kept).map_err(|why| {
        if let Why::Project(n) = why {
            return format!(
                "it holds or is inside {}: move that project elsewhere to have it shown, or turn \
                 Sandbox off",
                project(&kept.projects[n])
            );
        }
        if let Why::Git(n) = why {
            return format!(
                "it holds or is inside {}: move that repository elsewhere to have it shown, or \
                 turn Sandbox off",
                git(&kept.gits[n])
            );
        }
        match why {
            Why::Project(_) | Why::Git(_) => unreachable!(),
            Why::Pattern => "its path has a character the sandbox can't be given",
            Why::Home => "it holds your home folder",
            Why::Own => "it holds taskman's or a CLI's own files",
            Why::Repos => "it holds a project's checkout, a worktree or a clone",
            Why::Sockets => "it holds a folder of your unix sockets",
            Why::Drive => "it leads out of the Windows drives' folder",
        }
        .to_string()
    })
}

/// A project's git folder, as a refusal names it: `project acme's git folder
/// (/opt/repos/acme.git)`, or for the session's own, `this project's git folder (...)`.
fn git((name, folder): &(String, PathBuf)) -> String {
    let whose = match name.as_str() {
        "" => "this project's".to_string(),
        name => format!("project {}'s", crate::untrusted::line(name)),
    };
    format!("{whose} git folder ({})", crate::untrusted::path(folder))
}

/// Another project, as a refusal names it: `project acme's checkout (~/src/acme)`.
fn project((name, checkout): &(String, PathBuf)) -> String {
    let name = crate::untrusted::line(name);
    format!("project {name}'s checkout ({})", crate::untrusted::path(checkout))
}

/// The top folders a socket place never is: one of these holds far more than its sockets.
const SOCKET_TOPS: [&str; 5] = ["/", "/tmp", "/run", "/var/run", "/var/tmp"];

/// Where the user's unix sockets are, from the environment `env` taskman starts in and user id
/// `uid`: tmux's folder in /tmp and in `TMUX_TMPDIR`, and the folder of the socket `TMUX` names
/// (the background service's tmux server's, when taskman runs in it); the runtime folder
/// (`XDG_RUNTIME_DIR`: the user bus, gpg's agent, a rootless docker), and where it is by default;
/// the user bus's folder (`DBUS_SESSION_BUS_ADDRESS`); an ssh agent's; X's and ICE's; and
/// docker's socket. A socket right in one of `SOCKET_TOPS` is named itself.
pub fn socket_places(env: &[(OsString, OsString)], uid: u32) -> Vec<PathBuf> {
    let var = |name: &str| {
        let value = env.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        value.filter(|v| !v.is_empty()).map(PathBuf::from)
    };
    let place = |socket: &Path| match socket.parent() {
        Some(p) if !SOCKET_TOPS.iter().any(|t| Path::new(t) == p) => p.to_path_buf(),
        _ => socket.to_path_buf(),
    };
    let mut out = vec![PathBuf::from(format!("/tmp/tmux-{uid}"))];
    out.extend(var("TMUX_TMPDIR").map(|d| d.join(format!("tmux-{uid}"))));
    let tmux = var("TMUX");
    let tmux = tmux.as_deref().and_then(Path::to_str).and_then(|t| t.rsplitn(3, ',').nth(2));
    out.extend(tmux.filter(|t| !t.is_empty()).map(|t| place(Path::new(t))));
    out.extend(var("XDG_RUNTIME_DIR"));
    // Where it is by default too: an ssh or su login without pam_systemd doesn't say.
    out.push(PathBuf::from(format!("/run/user/{uid}")));
    let bus = var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
    for address in bus.to_str().unwrap_or_default().split(';') {
        let Some(keys) = address.strip_prefix("unix:") else { continue };
        let path = keys.split(',').find_map(|k| k.strip_prefix("path="));
        out.extend(path.map(|p| place(Path::new(p))));
    }
    out.extend(var("SSH_AUTH_SOCK").as_deref().map(place));
    out.extend(
        ["/tmp/.X11-unix", "/tmp/.ICE-unix", "/run/docker.sock", "/var/run/docker.sock"]
            .map(PathBuf::from),
    );
    out.retain(|p| p.is_absolute());
    out.dedup();
    out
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
            there("/run/user"),
            there("/run/user/1000/docs"),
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
        let sockets = [p("/run/user/1000"), p("/tmp/tmux-1000")];
        let kept = Kept {
            home: Path::new("/home/u"),
            own: &own,
            repos: &repos,
            projects: &[],
            gits: &[],
            drives: &drives,
            sockets: &sockets,
        };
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
            ("/run/user", "a folder of your unix sockets"),
            ("/run/user/1000/docs", "a folder of your unix sockets"),
        ] {
            let got = judged(path).unwrap_err();
            assert!(got.starts_with(&format!("Also readable: {path} ")), "{got}");
            assert!(got.contains(why), "{path}: {got}");
            // What it says to do, for a checkout, a clone or the state folder.
            if why == "own files" || why.ends_with("clone") || why.ends_with("worktree") {
                assert!(got.ends_with(": remove it from Also readable"), "{got}");
            }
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

    /// Where the user's sockets are: tmux's, the runtime folder (where its variable says and by
    /// default), the user bus's where its address says, an ssh agent's. A socket straight in /tmp
    /// names the socket, never /tmp; a relative one is dropped.
    #[test]
    fn the_users_socket_places_come_from_the_environment() {
        let env = |pairs: &[(&str, &str)]| -> Vec<(OsString, OsString)> {
            pairs.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))).collect()
        };
        let has = |places: &[PathBuf], p: &str| places.contains(&PathBuf::from(p));
        let places = socket_places(
            &env(&[
                ("TMUX_TMPDIR", "/work/sockets"),
                ("TMUX", "/srv/tmux/default,123,0"),
                ("DBUS_SESSION_BUS_ADDRESS", "unix:guid=1,path=/srv/bus/socket;tcp:x"),
            ]),
            1000,
        );
        for p in ["/tmp/tmux-1000", "/work/sockets/tmux-1000", "/srv/tmux", "/srv/bus"] {
            assert!(has(&places, p), "{p}: {places:?}");
        }
        assert!(has(&places, "/run/user/1000"), "{places:?}");
        let places =
            socket_places(&env(&[("SSH_AUTH_SOCK", "/tmp/agent.1"), ("TMUX", "rel,1,0")]), 1000);
        assert!(has(&places, "/tmp/agent.1"), "{places:?}");
        assert!(!places.iter().any(|p| p == Path::new("/tmp") || p.is_relative()), "{places:?}");
    }
}
