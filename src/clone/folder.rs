//! What taskman does to a clone's folder on the host: makes it, tidies it, deletes it and closes
//! it off. All of it goes through descriptors opened without following a link, from the record's
//! resolved parent (`Record::real`), which `check_path` found no one else can change. The folder
//! itself is the session's to write once it has run, so nothing here goes by its path past the
//! parent, and nothing is deleted until its identity, and for a clone still being made its token,
//! are the record's.

use super::{Identity, Record, TOKEN_FILE, identity, open_dir};
use std::ffi::{CString, OsStr};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

/// Why a folder at a record's path isn't touched: it can't be told to be taskman's.
pub fn not_ours(record: &Record) -> String {
    super::not_ours(record, true)
}

/// The record's parent folder, opened.
fn parent(record: &Record) -> io::Result<OwnedFd> {
    let parent = record.real.parent().ok_or_else(|| io::Error::other("no parent folder"))?;
    open_dir(None, parent.as_os_str())
}

fn name(record: &Record) -> &OsStr {
    record.real.file_name().unwrap_or_default()
}

/// Makes the record's folder, its `.git` and the token in it, each new (never one that was
/// there) and through the one before, for a clone to be built in: the folder's identity, which
/// the caller saves before anything else goes in. What it made is tidied away when a step fails.
pub fn make(record: &Record) -> Result<Identity, String> {
    let shown = crate::untrusted::path(&record.path);
    let parent = parent(record).map_err(|e| {
        format!("couldn't open the folder {shown} goes in: {e}; is its drive mounted?")
    })?;
    mkdir_at(&parent, name(record)).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => format!("{shown} is already there"),
        _ => format!("couldn't make {shown}: {e}"),
    })?;
    let made = (|| -> io::Result<Identity> {
        let dir = open_dir(Some(&parent), name(record))?;
        mkdir_at(&dir, OsStr::new(".git"))?;
        let git = open_dir(Some(&dir), OsStr::new(".git"))?;
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
        let token = create_at(&git, OsStr::new(TOKEN_FILE), flags, 0o600)?;
        std::fs::File::from(token).write_all(format!("{}\n", record.token).as_bytes())?;
        identity(&dir)
    })();
    made.map_err(|e| {
        let mut unsaved = record.clone();
        unsaved.identity = None;
        let _ = tidy(&unsaved);
        format!("couldn't make {shown}: {e}")
    })
}

/// Tidies away a folder made for `record` whose identity wasn't saved (taskman stopped, or the
/// save failed): its token, if it holds the record's, then its `.git` and the folder, each only
/// while empty, so nothing else is lost. Err (`not_ours`) when anything is left.
pub fn tidy(record: &Record) -> Result<(), String> {
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    let parent = match parent(record) {
        Err(e) if gone(&e) => return Ok(()),
        p => p.map_err(|_| not_ours(record))?,
    };
    let dir = match open_dir(Some(&parent), name(record)) {
        Err(e) if gone(&e) => return Ok(()),
        d => d.map_err(|_| not_ours(record))?,
    };
    if let Ok(git) = open_dir(Some(&dir), OsStr::new(".git")) {
        if super::holds_token(&dir, &record.token) {
            let _ = unlink_at(&git, OsStr::new(TOKEN_FILE), 0);
        }
        let _ = unlink_at(&dir, OsStr::new(".git"), libc::AT_REMOVEDIR);
    }
    unlink_at(&parent, name(record), libc::AT_REMOVEDIR).map_err(|_| not_ours(record))
}

/// Where a record's folder is: at its path, or renamed for removal (`Record::removing_name`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum At {
    Path,
    Removing,
}

/// Deletes the record's folder at `at` once its identity is the record's, and with `token`, its
/// `.git` holds the record's token: everything in it, each folder opened to its owner first (a
/// session's `chmod 000` doesn't stop it), no link followed, and the token last, so a deletion cut
/// short is still taskman's to finish. Nothing there is Ok.
pub fn delete(record: &Record, at: At, token: bool) -> Result<(), String> {
    let shown = crate::untrusted::path(&record.path);
    let removing = record.removing_name();
    let name = match at {
        At::Path => name(record),
        At::Removing => OsStr::new(&removing),
    };
    let parent = parent(record).map_err(|e| format!("couldn't open the folder of {shown}: {e}"))?;
    let dir = match open_dir(Some(&parent), name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        d => d.map_err(|_| not_ours(record))?,
    };
    let ours = match (record.identity, identity(&dir)) {
        (Some(saved), Ok(now)) => super::same(&saved, &now),
        _ => false,
    };
    if !ours || (token && !super::holds_token(&dir, &record.token)) {
        return Err(not_ours(record));
    }
    let failed = |e: io::Error| format!("couldn't delete {shown}: {e}");
    open_up(&dir).map_err(failed)?;
    remove_contents(&dir, Some(OsStr::new(".git"))).map_err(failed)?;
    match open_dir(Some(&dir), OsStr::new(".git")) {
        Ok(git) => {
            open_up(&git).map_err(failed)?;
            remove_contents(&git, Some(OsStr::new(TOKEN_FILE))).map_err(failed)?;
            match unlink_at(&git, OsStr::new(TOKEN_FILE), 0) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(failed(e)),
                _ => {}
            }
            unlink_at(&dir, OsStr::new(".git"), libc::AT_REMOVEDIR).map_err(failed)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => unlink_at(&dir, OsStr::new(".git"), 0).map_err(failed)?,
    }
    unlink_at(&parent, name, libc::AT_REMOVEDIR).map_err(failed)
}

/// Closes off the record's folder (mode 000), once its identity is the record's: through a
/// descriptor for its path only, which needs no permission on the folder, so a session that took
/// its own away can't stop it.
pub fn seal(record: &Record) -> Result<(), String> {
    let shown = crate::untrusted::path(&record.path);
    let parent = parent(record).map_err(|e| format!("couldn't open the folder of {shown}: {e}"))?;
    let dir = open_dir(Some(&parent), name(record))
        .map_err(|e| format!("couldn't close off {shown}: {e}"))?;
    match (record.identity, identity(&dir)) {
        (Some(saved), Ok(now)) if super::same(&saved, &now) => {}
        _ => return Err(not_ours(record)),
    }
    set_mode(&dir, 0).map_err(|e| format!("couldn't close off {shown}: {e}"))
}

/// The files of `dir` and everything under them, but `skip`: each folder opened to its owner,
/// emptied and removed, anything else unlinked. Entries are read before going into any, so only
/// one descriptor is held for each level.
fn remove_contents(dir: &OwnedFd, skip: Option<&OsStr>) -> io::Result<()> {
    let names: Vec<_> = std::fs::read_dir(fd_path(dir))?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<io::Result<_>>()?;
    for name in names.iter().filter(|n| Some(n.as_os_str()) != skip) {
        match open_dir(Some(dir), name) {
            Ok(sub) => {
                open_up(&sub)?;
                remove_contents(&sub, None)?;
                drop(sub);
                unlink_at(dir, name, libc::AT_REMOVEDIR)?;
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
                unlink_at(dir, name, 0)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Opens the folder `dir` to its owner (mode 700), to read and empty.
fn open_up(dir: &OwnedFd) -> io::Result<()> {
    set_mode(dir, 0o700)
}

fn set_mode(dir: &OwnedFd, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(fd_path(dir), std::fs::Permissions::from_mode(mode))
}

/// The path that names the open `fd` itself, whatever its folder is called now.
fn fd_path(fd: &OwnedFd) -> PathBuf {
    let dir = if cfg!(target_os = "linux") { "/proc/self/fd" } else { "/dev/fd" };
    PathBuf::from(format!("{dir}/{}", fd.as_raw_fd()))
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::Error::other("a name with a NUL in it"))
}

fn mkdir_at(dir: &OwnedFd, name: &OsStr) -> io::Result<()> {
    let c = c_name(name)?;
    // SAFETY: `c` is a NUL-terminated string that outlives the call; `dir` is open.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), 0o700) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn unlink_at(dir: &OwnedFd, name: &OsStr, flags: i32) -> io::Result<()> {
    let c = c_name(name)?;
    // SAFETY: as in `mkdir_at`.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), c.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn create_at(dir: &OwnedFd, name: &OsStr, flags: i32, mode: libc::c_uint) -> io::Result<OwnedFd> {
    let c = c_name(name)?;
    // SAFETY: as in `mkdir_at`; openat takes the mode as its variadic argument.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), c.as_ptr(), flags | libc::O_CLOEXEC, mode) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat succeeded, so `fd` is open and this process's alone.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clone::{Found, Stage, observe};
    use std::os::unix::fs::PermissionsExt;

    /// A Cloning record for a clone at `name` in a scratch folder of its own, with a sentinel
    /// folder beside it that nothing may touch.
    fn record(name: &str) -> Record {
        let root = crate::store::state_dir().join("clone-folder").join(name);
        std::fs::create_dir_all(root.join("sentinel")).unwrap();
        std::fs::write(root.join("sentinel/keep"), "keep").unwrap();
        let real = std::fs::canonicalize(&root).unwrap().join("clone");
        let mut r = crate::clone::tests::record(Stage::Cloning);
        (r.path, r.real, r.identity) = (root.join("clone"), real, None);
        r
    }

    fn sentinel_kept(r: &Record) {
        let keep = r.path.parent().unwrap().join("sentinel/keep");
        assert_eq!(std::fs::read_to_string(keep).unwrap(), "keep");
    }

    /// The folder is made with its `.git` and token, and its identity is what `observe` finds;
    /// one that's there already is refused.
    #[test]
    fn makes_the_folder_with_its_token() {
        let mut r = record("make");
        r.identity = Some(make(&r).unwrap());
        assert_eq!(observe(&r).at_path, Found::Ours { token: true, sealed: false });
        let token = std::fs::read_to_string(r.path.join(".git").join(TOKEN_FILE)).unwrap();
        assert_eq!(token.trim(), r.token);
        assert!(make(&r).unwrap_err().contains("already there"));
        sentinel_kept(&r);
    }

    /// A folder made but not saved is tidied while it holds only what taskman put there; with
    /// anything more, or another token, it's left.
    #[test]
    fn tidies_only_an_empty_folder() {
        let r = record("tidy");
        make(&r).unwrap();
        assert_eq!(tidy(&r), Ok(()));
        assert!(!r.path.exists());
        assert_eq!(tidy(&r), Ok(()), "nothing there is tidy");
        make(&r).unwrap();
        std::fs::write(r.path.join("work.txt"), "the user's").unwrap();
        assert_eq!(tidy(&r), Err(not_ours(&r)));
        assert!(r.path.join("work.txt").exists());
        let other = record("tidy-token");
        make(&Record { token: "0000000000000000".into(), ..other.clone() }).unwrap();
        assert!(tidy(&other).is_err(), "another token was taken away");
        assert!(other.path.join(".git").join(TOKEN_FILE).exists());
        sentinel_kept(&r);
    }

    /// A clone is deleted only when its identity, and its token when asked, are the record's;
    /// all of it, even folders a session closed off and links, without following one.
    #[test]
    fn deletes_only_its_own_folder_whatever_the_session_did() {
        let mut r = record("delete");
        r.identity = Some(make(&r).unwrap());
        let outside = r.path.parent().unwrap().join("sentinel");
        let deep = (0..50).fold(r.path.join("deep"), |p, i| p.join(i.to_string()));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("f"), "x").unwrap();
        std::fs::create_dir_all(r.path.join("locked/inner")).unwrap();
        std::fs::write(r.path.join("locked/inner/f"), "x").unwrap();
        std::fs::set_permissions(r.path.join("locked/inner"), PermissionsExt::from_mode(0o000))
            .unwrap();
        std::fs::set_permissions(r.path.join("locked"), PermissionsExt::from_mode(0o000)).unwrap();
        std::os::unix::fs::symlink(&outside, r.path.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, r.path.join(".git/link")).unwrap();
        // Another record with the same path but no identity, or another token, deletes nothing.
        let unsaved = Record { identity: None, ..r.clone() };
        assert_eq!(delete(&unsaved, At::Path, false), Err(not_ours(&r)));
        let wrong = Record { token: "0000000000000000".into(), ..r.clone() };
        assert_eq!(delete(&wrong, At::Path, true), Err(not_ours(&r)));
        std::fs::set_permissions(&r.path, PermissionsExt::from_mode(0o100)).unwrap();
        assert_eq!(delete(&r, At::Path, true), Ok(()));
        assert!(!r.path.exists());
        sentinel_kept(&r);
        assert_eq!(delete(&r, At::Path, true), Ok(()), "nothing there is deleted");
    }

    /// A folder at the path that isn't the one made (a new one, after the made one went) isn't
    /// deleted; one renamed for removal is.
    #[test]
    fn deletes_by_identity_at_either_name() {
        let mut r = record("identity");
        r.identity = Some(make(&r).unwrap());
        let parent = r.path.parent().unwrap().to_path_buf();
        std::fs::rename(&r.path, parent.join(r.removing_name())).unwrap();
        std::fs::create_dir(&r.path).unwrap();
        assert_eq!(delete(&r, At::Path, false), Err(not_ours(&r)));
        assert!(r.path.exists());
        assert_eq!(delete(&r, At::Removing, false), Ok(()));
        assert!(!parent.join(r.removing_name()).exists());
    }

    /// Sealing closes off the folder by identity, also when the session took its own access
    /// away; another folder at the path isn't touched.
    #[test]
    fn seals_only_its_own_folder() {
        let mut r = record("seal");
        r.identity = Some(make(&r).unwrap());
        std::fs::set_permissions(&r.path, PermissionsExt::from_mode(0o100)).unwrap();
        assert_eq!(seal(&r), Ok(()));
        let mode = std::fs::symlink_metadata(&r.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0);
        std::fs::set_permissions(&r.path, PermissionsExt::from_mode(0o700)).unwrap();
        assert_eq!(delete(&r, At::Path, false), Ok(()));
        std::fs::create_dir(&r.path).unwrap();
        assert_eq!(seal(&r), Err(not_ours(&r)));
        let mode = std::fs::symlink_metadata(&r.path).unwrap().permissions().mode();
        assert_ne!(mode & 0o777, 0);
    }
}
