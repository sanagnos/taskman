//! A sandboxed session's temporary folders (docs/design.md, "Sandboxed sessions"). Each session
//! gets one of its own, given to the CLI as `TMPDIR` and `CLAUDE_CODE_TMPDIR`, in a root only the
//! user can make folders in and no one can list. Left to itself, the CLI's commands would write in
//! the folder every Claude session of the user shares (`claude-<uid>`), where unsandboxed sessions
//! keep what they read back, such as their background commands' output. Those shared folders are
//! made here before a sandboxed session starts, so they're there to be hidden from it and kept off
//! its programs' paths (the write list).

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The root's mode: the user can make folders in it and enter one by its name, and no one can
/// list it, the user's own sandboxed sessions included, so one finds no other's folder: each has
/// a random name, and `/proc`, where another's environment would name it, isn't theirs to see.
pub const ROOT_MODE: u32 = 0o300;

/// A session's folder's mode.
pub const SESSION_MODE: u32 = 0o700;

/// The folder the root goes in: `/tmp`, a short path, as the CLI makes its sandbox's unix sockets
/// in a session's temporary folder and a socket's path can't be long (`NAME_HEX`). In unit tests,
/// the scratch state folder's; for tests/ (debug builds only), `TASKMAN_TEST_SANDBOX_TMP`, so
/// they leave nothing in `/tmp`.
pub fn parent() -> PathBuf {
    #[cfg(test)]
    return crate::store::state_dir().join("sandbox-tmp");
    #[cfg(not(test))]
    match crate::service::test_var("TASKMAN_TEST_SANDBOX_TMP") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from("/tmp"),
    }
}

/// How many hex digits name the root and each session's folder: 64 bits each, too many to guess,
/// and short, as the sandbox makes its proxy's unix sockets in the session's folder, and a
/// socket's path is limited to about a hundred bytes (`SESSION_PATH_MAX`). The root can't be
/// listed, though its name can be learned (a jail's command line shows its binds to anyone who
/// can read `/proc`), which is why nothing here takes a root by its name alone.
const NAME_HEX: usize = 16;

/// The longest a session's folder's path may be. Claude Code 2.1.346's sandbox started with the
/// session's `TMPDIR` (as taskman sets it) 74 characters long, and failed at 83 saying it couldn't
/// create its bridge sockets (the old branch's runs, in its design notes). With `/tmp` and the
/// longest uid the path is 57 (a unit test keeps it so), which leaves room for what the CLI adds
/// under it; a longer one, possible only through tests' own parent folder, refuses the start.
pub const SESSION_PATH_MAX: usize = 64;

/// Why a session's folder in `root` would be too long a path for the sandbox's sockets, `most`
/// characters at most (`SESSION_PATH_MAX`, or a unit test's `LIMIT`).
fn too_long(root: &Path, most: usize) -> Option<String> {
    let length = root.as_os_str().len() + 1 + NAME_HEX;
    (length > most).then(|| {
        format!(
            "a temporary folder in {} would be {length} characters long, and the sandbox's \
             sockets need it {most} at most",
            crate::untrusted::path(root)
        )
    })
}

/// The limit `session` holds a session's folder's path to: `SESSION_PATH_MAX`, but in a unit test,
/// whose root is in its long scratch folder, none unless the test sets one (`LIMIT`).
fn limit() -> usize {
    #[cfg(test)]
    return tests::LIMIT.get();
    #[cfg(not(test))]
    SESSION_PATH_MAX
}

/// Where the roots are recorded in taskman's state, so the TUI and `taskman resume` use the same
/// one: the one in use on the first line, then any it replaced while they're still there, which
/// stay on the write list (`noted_roots`) for the sessions still in them. The lock beside it keeps
/// two processes from each making one.
fn note(state: &Path) -> PathBuf {
    state.join("sandbox-tmp.root")
}

/// The absolute paths `note` records, each as written, whether or not it checks out.
pub fn noted_roots(state: &Path) -> Vec<PathBuf> {
    let text = std::fs::read(note(state)).unwrap_or_default();
    (text.split(|b| *b == b'\n'))
        .map(|l| PathBuf::from(std::ffi::OsStr::from_bytes(l.trim_ascii())))
        .filter(|p| p.is_absolute())
        .collect()
}

/// The root recorded in state folder `state` for parent `parent`, while it still checks out: in
/// `parent`, shaped as `ready_root` names one (`root_shaped`), and the user's alone with
/// `ROOT_MODE`.
pub fn noted_root(state: &Path, parent: &Path) -> Option<PathBuf> {
    let root = noted_roots(state).into_iter().next()?;
    let ours = root_shaped(&root, parent, uid()) && private(&root, ROOT_MODE);
    ours.then_some(root)
}

/// Makes the root in `parent`, or takes the one recorded in state folder `state`: a random name
/// made with `mkdir`, which fails if anything is there, so another user can't make it first,
/// whereas a fixed name someone else took would refuse every sandboxed start. A recorded one
/// that's gone (a restart cleared `/tmp`) or doesn't check out is replaced. Err says why there's
/// none, for a start that's refused.
pub fn ready_root(state: &Path, parent: &Path) -> Result<PathBuf, String> {
    let _lock = crate::store::private_dir(state)
        .and_then(|()| lock(&state.join("sandbox-tmp.lock")))
        .map_err(|e| format!("couldn't lock taskman's temporary folders: {e}"))?;
    if let Some(root) = noted_root(state, parent) {
        return Ok(root);
    }
    let shown = crate::untrusted::path(parent);
    std::fs::create_dir_all(parent).map_err(|e| format!("couldn't make {shown}: {e}"))?;
    let root = new_private(parent, &format!("taskman-{}-", uid()), ROOT_MODE)?;
    // The roots it replaces stay noted while they're there, for the sessions still in them.
    let earlier = noted_roots(state).into_iter().filter(|r| std::fs::symlink_metadata(r).is_ok());
    let mut text = root.as_os_str().as_bytes().to_vec();
    for r in earlier {
        text.push(b'\n');
        text.extend(r.as_os_str().as_bytes());
    }
    crate::store::write_atomic(&note(state), &text)
        .map_err(|e| format!("couldn't note its temporary folders in taskman's state: {e}"))?;
    Ok(root)
}

/// The session's own folder in `root`, by name: `kept`, the one its record names, when the start
/// isn't `fresh` and it still checks out, or else a new one, so nothing an earlier conversation
/// left carries across. Called once the session's owner lock is held, so it never replaces the
/// folder of a session running elsewhere; the caller saves the name on the record and discards
/// the one it replaces (`discard`). Err says why there's none, and the session doesn't start.
pub fn session(root: &Path, kept: Option<&str>, fresh: bool) -> Result<String, String> {
    if let Some(why) = too_long(root, limit()) {
        return Err(why);
    }
    if !fresh && let Some(name) = kept.filter(|n| hex(n)) {
        let dir = root.join(name);
        if private(&dir, SESSION_MODE) {
            return Ok(name.to_string());
        }
    }
    let made = new_private(root, "", SESSION_MODE)?;
    Ok(made.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string())
}

/// Deletes session folder `name` in each root noted in the state folder `state` (`noted_roots`),
/// roots in `parent`, on a thread: what a session left there can take a while to delete, and the
/// root it's in may have been replaced since it was made. Only a folder of the user's shaped as
/// `session` names one in a root shaped as `ready_root` makes one, so a record that somehow named
/// another folder deletes nothing.
pub fn discard(state: PathBuf, parent: PathBuf, name: String) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let me = uid();
        for root in noted_roots(&state) {
            let dir = root.join(&name);
            // The root itself first, never followed: a link put at a cleared root's name would
            // lead elsewhere.
            let root_ours = root_shaped(&root, &parent, me) && private(&root, ROOT_MODE);
            let theirs = std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && m.uid() == me);
            if hex(&name) && root_ours && theirs {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    })
}

/// The temporary folders Claude sessions of user `uid` share, given the environment `env` the
/// TUI's unsandboxed sessions inherit: `claude-<uid>` in `parent` (`/tmp`), in `TMPDIR` and in
/// `CLAUDE_CODE_TMPDIR`, each where it's absolute.
pub fn shared(env: &[(OsString, OsString)], uid: u32, parent: &Path) -> Vec<PathBuf> {
    let name = format!("claude-{uid}");
    let mut out = vec![parent.join(&name)];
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

/// The environment the TUI's sessions inherit, for `shared`. In unit tests, without `TMPDIR` and
/// `CLAUDE_CODE_TMPDIR`, which are the test runner's (a Claude session's own, when one runs them),
/// so no test makes a folder there.
pub fn tui_env() -> Vec<(OsString, OsString)> {
    let env = std::env::vars_os();
    if cfg!(test) {
        env.filter(|(k, _)| k != "TMPDIR" && k != "CLAUDE_CODE_TMPDIR").collect()
    } else {
        env.collect()
    }
}

/// Where the write list's temporary folders are, taken on the caller's thread (a unit test's state
/// folder is its thread's own) and looked at later on a worker's (`folders`).
#[derive(Debug, Clone)]
pub struct Places {
    pub state: PathBuf,
    pub parent: PathBuf,
    pub env: Vec<(OsString, OsString)>,
}

impl Places {
    /// This process's: the state folder, `parent`, and `tui_env`.
    pub fn here() -> Places {
        Places { state: crate::store::state_dir(), parent: parent(), env: tui_env() }
    }

    /// The temporary folders a sandboxed session can write: every root recorded (`noted_roots`),
    /// whether or not it still checks out, as the list fails wide, and the shared folders
    /// (`shared`).
    pub fn folders(&self) -> Vec<PathBuf> {
        let roots = noted_roots(&self.state);
        roots.into_iter().chain(shared(&self.env, uid(), &self.parent)).collect()
    }
}

/// Makes each of the shared folders `dirs` (`shared`) where its parent is there and it isn't
/// yet, mode 700, as the CLI would: what's there as a sandboxed session starts is hidden from it,
/// whereas one an unsandboxed session made later wouldn't be. Err when one isn't a folder of the
/// user's.
pub fn ready_shared(dirs: &[PathBuf]) -> Result<(), String> {
    let me = uid();
    for dir in dirs {
        // A temporary folder that isn't there holds no shared folder to hide.
        if !dir.parent().is_some_and(Path::is_dir) {
            continue;
        }
        let _ = std::fs::DirBuilder::new().mode(0o700).create(dir);
        let meta = std::fs::symlink_metadata(dir);
        if !meta.is_ok_and(|m| m.is_dir() && m.uid() == me) {
            return Err(format!(
                "{} isn't a folder of yours, and Claude sessions keep their background commands' \
                 output there: if another user made it, ask an administrator to remove it",
                crate::untrusted::path(dir)
            ));
        }
    }
    Ok(())
}

/// Whether `root` reads as a root `ready_root` made for user `uid` in `parent`.
pub fn root_shaped(root: &Path, parent: &Path, uid: u32) -> bool {
    let prefix = format!("taskman-{uid}-");
    let name = root.file_name().and_then(|n| n.to_str());
    root.parent() == Some(parent) && name.and_then(|n| n.strip_prefix(&prefix)).is_some_and(hex)
}

/// Whether `name` reads as a random name (`random_hex`).
fn hex(name: &str) -> bool {
    name.len() == NAME_HEX && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Makes a folder with a random name starting `prefix` in `parent`, as `mkdir` makes it (never
/// one that's there), then gives it `mode` and checks it (`private`).
fn new_private(parent: &Path, prefix: &str, mode: u32) -> Result<PathBuf, String> {
    let shown = crate::untrusted::path(parent);
    for _ in 0..8 {
        let name =
            crate::util::random_hex().map_err(|e| format!("couldn't read /dev/urandom: {e}"))?;
        let made = parent.join(format!("{prefix}{name}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&made) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("couldn't make a folder in {shown}: {e}")),
        }
        set_mode(&made, mode)
            .map_err(|e| format!("couldn't set a folder's mode in {shown}: {e}"))?;
        if !private(&made, mode) {
            return Err(format!("a folder taskman made in {shown} isn't yours alone"));
        }
        return Ok(made);
    }
    Err(format!("couldn't make a folder of its own in {shown}"))
}

/// Gives the folder at `path` mode `mode` through a descriptor opened without following a link,
/// so a link put in its place is never what changes.
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        // A folder of mode 300 can't be opened to read: open it for its path only.
        .or_else(|_| {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_PATH)
                .open(path)
        })?;
    let proc = format!("/proc/self/fd/{}", dir.as_raw_fd());
    std::fs::set_permissions(proc, std::fs::Permissions::from_mode(mode))
}

/// Whether session folder `name` in `root` is still as `ready_root` and `session` made them:
/// folders of the user's, not links, the root closed to listing.
pub fn still_private(root: &Path, name: &str) -> bool {
    hex(name) && private(root, ROOT_MODE) && private(&root.join(name), SESSION_MODE)
}

/// Whether `path` is a folder (not a link) of the user's, with mode `mode` exactly.
fn private(path: &Path, mode: u32) -> bool {
    let me = uid();
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_dir() && m.uid() == me && m.permissions().mode() & 0o7777 == mode)
}

/// Takes the lock file at `path`, trying for two seconds.
fn lock(path: &Path) -> io::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    for _ in 0..100 {
        // SAFETY: flock on a descriptor this function owns; it reads or writes no memory.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err(io::Error::new(io::ErrorKind::WouldBlock, "another taskman holds it"))
}

fn uid() -> u32 {
    // SAFETY: getuid reads no memory and can't fail.
    unsafe { libc::getuid() }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// The limit `session` holds this test's folders to (`limit`): none, but where a test sets
        /// one, as its scratch folder is a long path.
        pub static LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    }

    fn places(name: &str) -> (PathBuf, PathBuf) {
        let base = crate::store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&base);
        let (state, parent) = (base.join("state"), base.join("tmp"));
        std::fs::create_dir_all(&state).unwrap();
        (state, parent)
    }

    #[test]
    fn the_root_is_made_once_private_and_unlistable_and_replaced_when_it_doesnt_check_out() {
        let (state, parent) = places("temp-root");
        let root = ready_root(&state, &parent).unwrap();
        assert!(root_shaped(&root, &parent, uid()));
        let mode = std::fs::metadata(&root).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o300, "only makes folders and enters them, never lists");
        assert_eq!(ready_root(&state, &parent).unwrap(), root, "the one recorded is taken");
        assert_eq!(noted_root(&state, &parent), Some(root.clone()));
        // Opened up, it's no longer the user's alone, and a new one replaces it; the one it
        // replaced stays noted while it's there, for the sessions still in it.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(noted_root(&state, &parent), None);
        let again = ready_root(&state, &parent).unwrap();
        assert_ne!(again, root);
        assert_eq!(noted_roots(&state), [again.clone(), root.clone()]);
        let places = Places { state: state.clone(), parent: parent.clone(), env: Vec::new() };
        let folders = places.folders();
        assert!(folders.contains(&root) && folders.contains(&again), "{folders:?}");
        std::fs::remove_dir(&root).unwrap();
        std::fs::set_permissions(&again, std::fs::Permissions::from_mode(0o700)).unwrap();
        let third = ready_root(&state, &parent).unwrap();
        assert_eq!(noted_roots(&state), [third, again], "a root that's gone is let go of");
        // A note naming another folder isn't taken, though it's the user's alone.
        let elsewhere = parent.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        set_mode(&elsewhere, ROOT_MODE).unwrap();
        assert!(private(&elsewhere, ROOT_MODE));
        std::fs::write(note(&state), elsewhere.as_os_str().as_bytes()).unwrap();
        assert_eq!(noted_root(&state, &parent), None);
    }

    #[test]
    fn a_session_keeps_its_folder_on_a_resume_and_gets_a_new_one_when_fresh() {
        let (state, parent) = places("temp-session");
        let root = ready_root(&state, &parent).unwrap();
        let first = session(&root, None, true).unwrap();
        assert!(hex(&first));
        let mode = std::fs::metadata(root.join(&first)).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, SESSION_MODE);
        assert_eq!(session(&root, Some(&first), false).unwrap(), first);
        let fresh = session(&root, Some(&first), true).unwrap();
        assert_ne!(fresh, first);
        // A name that isn't one of taskman's, or a folder that's gone, gets a new one.
        assert_ne!(session(&root, Some("../x"), false).unwrap(), "../x");
        std::fs::remove_dir(root.join(&first)).unwrap();
        assert_ne!(session(&root, Some(&first), false).unwrap(), first);
        // Discarded, only a folder of the right shape goes, from whichever noted root holds it.
        discard(state.clone(), parent.clone(), fresh.clone()).join().unwrap();
        assert!(!root.join(&fresh).exists());
        let other = root.join("keep");
        std::fs::create_dir(&other).unwrap();
        discard(state.clone(), parent.clone(), "keep".into()).join().unwrap();
        assert!(other.exists());
        let earlier = session(&root, None, true).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let now = ready_root(&state, &parent).unwrap();
        assert_ne!(now, root, "the root wasn't replaced");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(ROOT_MODE)).unwrap();
        discard(state.clone(), parent.clone(), earlier.clone()).join().unwrap();
        assert!(!root.join(&earlier).exists(), "left in a replaced root");
        // A link at a root's name leads nowhere it would delete, a folder shaped as a root is
        // included: only the link itself is looked at.
        let elsewhere = parent.join("elsewhere");
        let name = "0123456789abcdef";
        std::fs::create_dir_all(elsewhere.join(name)).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(ROOT_MODE)).unwrap();
        let planted = parent.join(format!("taskman-{}-{}", uid(), "f".repeat(NAME_HEX)));
        std::os::unix::fs::symlink(&elsewhere, &planted).unwrap();
        let mut noted = std::fs::read(note(&state)).unwrap();
        noted.extend(b"\n");
        noted.extend(planted.as_os_str().as_bytes());
        std::fs::write(note(&state), noted).unwrap();
        assert!(noted_roots(&state).contains(&planted));
        discard(state.clone(), parent.clone(), name.into()).join().unwrap();
        assert!(elsewhere.join(name).exists());
    }

    #[test]
    fn a_session_folders_path_stays_short_enough_for_the_sandboxs_sockets() {
        let root = format!("/tmp/taskman-{}-{}", u32::MAX, "f".repeat(NAME_HEX));
        assert_eq!(too_long(Path::new(&root), SESSION_PATH_MAX), None);
        assert_eq!(root.len() + 1 + NAME_HEX, 57);
        let long = format!("/tmp/a-longer-parent-folder/taskman-{}-{}", u32::MAX, "f".repeat(16));
        let why = too_long(Path::new(&long), SESSION_PATH_MAX).unwrap();
        assert!(why.contains("would be 80 characters long"), "{why}");
        // And a session's folder is held to it.
        let (state, parent) = places("temp-too-long");
        let root = ready_root(&state, &parent).unwrap();
        let length = root.as_os_str().len() + 1 + NAME_HEX;
        LIMIT.set(length - 1);
        let why = session(&root, None, true).unwrap_err();
        assert!(why.contains(&format!("would be {length} characters long")), "{why}");
        LIMIT.set(length);
        assert!(session(&root, None, true).is_ok());
    }

    #[test]
    fn shared_folders_are_named_from_tmp_and_the_environment_and_made_if_missing() {
        let (_, parent) = places("temp-shared");
        let other = parent.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let env: Vec<(OsString, OsString)> = vec![
            ("TMPDIR".into(), other.clone().into()),
            ("CLAUDE_CODE_TMPDIR".into(), "relative".into()),
        ];
        let dirs = shared(&env, 1000, &parent);
        assert_eq!(dirs, [parent.join("claude-1000"), other.join("claude-1000")]);
        let mine = shared(&env, uid(), &parent);
        ready_shared(&mine).unwrap();
        for d in &mine {
            assert!(private(d, 0o700), "{}", d.display());
        }
        // One that's a link isn't the user's folder.
        let linked = parent.join("linked");
        std::fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(&other, linked.join(format!("claude-{}", uid()))).unwrap();
        let env = vec![("TMPDIR".into(), linked.clone().into())];
        assert!(ready_shared(&shared(&env, uid(), &parent)).is_err());
    }
}
