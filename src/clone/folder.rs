//! What taskman does to a clone's folder on the host: makes it, tidies it, deletes it and closes
//! it off. All of it goes through descriptors opened without following a link, from the record's
//! resolved parent (`Record::real`), which `check_path` found no one else can change. The folder
//! itself is the session's to write once it has run, so nothing here goes by its path past the
//! parent, and nothing is deleted or closed off until its identity is the record's, and where that
//! alone can't tell (no birth time saved, or a clone still being made) its token too. Linux only,
//! as sandboxed sessions are: elsewhere a folder can't be opened for its path alone, and one a
//! session took its own access to couldn't be opened at all.

use super::{At, Identity, Record, TOKEN_FILE, identity, open_dir};
use std::ffi::{CString, OsStr, OsString};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::Duration;

/// How long closing off or tidying a folder may take: a look at a few entries.
const QUICK_LIMIT: Duration = Duration::from_secs(30);

/// How long deleting a clone may take: every file of a checkout.
const DELETE_LIMIT: Duration = Duration::from_secs(30 * 60);

/// How deep a deletion goes. Past it, the deletion stops and the folder is left (closed off),
/// rather than holding a descriptor for each of many thousand levels a session can make.
const DEPTH_LIMIT: usize = 256;

/// What a deletion or a tidy found. `NotThere` isn't proof the folder is gone: a drive that
/// isn't mounted shows nothing at the path either, so a caller that forgets the record on it
/// has looked at the parent first (`observe`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gone {
    Removed,
    NotThere,
}

/// Why a folder at a record's path isn't touched: it can't be told to be taskman's.
pub fn not_ours(record: &Record) -> String {
    super::not_ours(record, true)
}

fn linux_only() -> Result<(), String> {
    if cfg!(target_os = "linux") {
        Ok(())
    } else {
        Err("sandboxed sessions run on Linux only".into())
    }
}

/// The record's parent folder, opened.
fn parent(record: &Record) -> io::Result<OwnedFd> {
    let parent = record.real.parent().ok_or_else(|| io::Error::other("no parent folder"))?;
    open_dir(None, parent.as_os_str())
}

fn name(record: &Record) -> &OsStr {
    record.real.file_name().unwrap_or_default()
}

fn name_at(record: &Record, at: At) -> OsString {
    match at {
        At::Path => name(record).to_os_string(),
        At::Removing => record.removing_name().into(),
    }
}

/// Makes the record's folder, its `.git` and the token in it, each new (never one that was
/// there) and through the one before, and on the disk before it says so: the folder's identity,
/// which the caller saves before anything else goes in. What it made is taken away again when a
/// step fails.
pub fn make(record: &Record) -> Result<Identity, String> {
    linux_only()?;
    let shown = crate::untrusted::path(&record.path);
    let parent = parent(record).map_err(|e| {
        format!("couldn't open the folder {shown} goes in: {e}; is its drive mounted?")
    })?;
    mkdir_at(&parent, name(record)).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => format!("{shown} is already there"),
        _ => format!("couldn't make {shown}: {e}"),
    })?;
    // The token, made with O_EXCL a moment ago, goes whatever it holds (a write cut short), then
    // whatever else is empty.
    let fail = |e: io::Error, git: Option<&OwnedFd>| {
        if let Some(git) = git {
            let _ = unlink_at(git, OsStr::new(TOKEN_FILE), 0);
        }
        let _ = tidy_now(&Record { identity: None, ..record.clone() });
        format!("couldn't make {shown}: {e}")
    };
    let dir = open_dir(Some(&parent), name(record)).map_err(|e| fail(e, None))?;
    mkdir_at(&dir, OsStr::new(".git")).map_err(|e| fail(e, None))?;
    let git = open_dir(Some(&dir), OsStr::new(".git")).map_err(|e| fail(e, None))?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
    let token = create_at(&git, OsStr::new(TOKEN_FILE), flags, 0o600).map_err(|e| fail(e, None))?;
    let written = (|| {
        let mut token = std::fs::File::from(token);
        let line = format!("{}\n", record.token);
        let (first, rest) = line.as_bytes().split_at(line.len() / 2);
        token.write_all(first)?;
        fail_point("token")?;
        token.write_all(rest)?;
        token.sync_all()?;
        sync(&git)?;
        sync(&dir)?;
        // The parent's entry for it, where the parent can be read.
        let _ = sync(&parent);
        identity(&dir)
    })();
    written.map_err(|e| fail(e, Some(&git)))
}

/// Tidies away a folder made for `record` that no session has had: its token, if it holds the
/// record's, then its `.git` and the folder, each only while empty, so nothing else is lost. For
/// one whose identity wasn't saved (taskman stopped, or the save failed), or a deletion cut short
/// after its token went. Err (`not_ours`) when anything is left.
pub fn tidy(record: &Record) -> Result<Gone, String> {
    limited(QUICK_LIMIT, record, tidy_now)
}

fn tidy_now(record: &Record) -> Result<Gone, String> {
    linux_only()?;
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    let parent = match parent(record) {
        Err(e) if gone(&e) => return Ok(Gone::NotThere),
        p => p.map_err(|_| not_ours(record))?,
    };
    let dir = match open_dir(Some(&parent), name(record)) {
        Err(e) if gone(&e) => return Ok(Gone::NotThere),
        d => d.map_err(|_| not_ours(record))?,
    };
    if let Ok(git) = open_dir(Some(&dir), OsStr::new(".git")) {
        if super::holds_token(&dir, &record.token) {
            let _ = unlink_at(&git, OsStr::new(TOKEN_FILE), 0);
        }
        let _ = unlink_at(&dir, OsStr::new(".git"), libc::AT_REMOVEDIR);
    }
    match unlink_at(&parent, name(record), libc::AT_REMOVEDIR) {
        Ok(()) => Ok(Gone::Removed),
        Err(_) => Err(not_ours(record)),
    }
}

/// Deletes the record's folder at `at` once it's surely the record's (`surely_ours`; with
/// `token`, its token is asked for whatever the identity says, as for a clone being made):
/// everything in it, each folder opened to its owner first (a session's `chmod 000` doesn't stop
/// it), no link followed and no other file system entered, and the token last, so a deletion
/// cut short is still taskman's to finish. One that fails is left closed off (mode 000), unless
/// it's a clone being made (`token`): no session has had that one, and recovery reads its token.
pub fn delete(record: &Record, at: At, token: bool) -> Result<Gone, String> {
    limited(DELETE_LIMIT, record, move |r| delete_now(r, at, token))
}

fn delete_now(record: &Record, at: At, token: bool) -> Result<Gone, String> {
    linux_only()?;
    let shown = crate::untrusted::path(&record.path);
    let name = name_at(record, at);
    let parent = parent(record).map_err(|e| format!("couldn't open the folder of {shown}: {e}"))?;
    let dir = match open_dir(Some(&parent), &name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Gone::NotThere),
        d => d.map_err(|_| not_ours(record))?,
    };
    if !surely_ours(record, &dir, token) {
        return Err(not_ours(record));
    }
    let removed = remove_all(&dir)
        .and_then(|()| fail_point("folder"))
        .and_then(|()| unlink_at(&parent, &name, libc::AT_REMOVEDIR));
    removed.map(|()| Gone::Removed).map_err(|e| {
        if !token {
            let _ = set_mode(&dir, 0);
        }
        format!("couldn't delete {shown}: {e}")
    })
}

/// Whether the open folder `dir` is surely the record's: its identity is, and where that can't
/// tell alone (no birth time saved) or `token` asks, its token is in it. A folder closed off is
/// opened just enough to read the token, and closed off again when it isn't the record's.
fn surely_ours(record: &Record, dir: &OwnedFd, token: bool) -> bool {
    let Some(saved) = record.identity else { return false };
    if !identity(dir).is_ok_and(|now| super::same(&saved, &now)) {
        return false;
    }
    if saved.birth.is_some() && !token {
        return true;
    }
    let shut = super::closed_off(dir);
    if shut && set_mode(dir, 0o100).is_err() {
        return false;
    }
    let held = super::holds_token(dir, &record.token);
    if shut && !held {
        let _ = set_mode(dir, 0);
    }
    held
}

/// Everything in the open folder `top`: the work tree, then `.git`'s contents, then its token
/// (when it's a file; anything else there is a session's, and goes with the rest), then `.git`.
fn remove_all(top: &OwnedFd) -> io::Result<()> {
    let mount = mount_id(top);
    open_up(top)?;
    remove_tree(top, Some(OsStr::new(".git")), mount)?;
    fail_point("work")?;
    match open_dir(Some(top), OsStr::new(".git")) {
        Ok(git) => {
            if mount.is_some() && mount_id(&git) != mount {
                return Err(io::Error::other("another file system is mounted inside it"));
            }
            open_up(&git)?;
            let token = OsStr::new(TOKEN_FILE);
            let file = is_file_at(&git, token);
            remove_tree(&git, file.then_some(token), mount)?;
            fail_point("git")?;
            if file {
                unlink_at(&git, token, 0)?;
            }
            fail_point("token")?;
            drop(git);
            unlink_at(top, OsStr::new(".git"), libc::AT_REMOVEDIR)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => unlink_at(top, OsStr::new(".git"), 0),
    }
}

/// Closes off the record's folder at `at` (mode 000), once it's surely the record's
/// (`super::sealable`: its identity, and without a birth time saved, its token; one closed off
/// already is left so): through a descriptor for its path only, which needs no permission on the
/// folder, so a session that took its own away can't stop it.
pub fn seal(record: &Record, at: At) -> Result<(), String> {
    limited(QUICK_LIMIT, record, move |r| seal_now(r, at))
}

fn seal_now(record: &Record, at: At) -> Result<(), String> {
    linux_only()?;
    let shown = crate::untrusted::path(&record.path);
    let parent = parent(record).map_err(|e| format!("couldn't open the folder of {shown}: {e}"))?;
    let dir = open_dir(Some(&parent), &name_at(record, at))
        .map_err(|e| format!("couldn't close off {shown}: {e}"))?;
    let ours = record.identity.zip(identity(&dir).ok()).is_some_and(|(s, n)| super::same(&s, &n));
    let shut = super::closed_off(&dir);
    if !ours || !super::sealable(record, !shut && super::holds_token(&dir, &record.token), shut) {
        return Err(not_ours(record));
    }
    set_mode(&dir, 0).map_err(|e| format!("couldn't close off {shown}: {e}"))
}

/// `f` on the record, on a thread of its own, given up on after `limit`: a drive that stops
/// answering (a hung network mount) holds up nothing else, and the record is left as it is.
fn limited<T: Send + 'static>(
    limit: Duration,
    record: &Record,
    f: impl FnOnce(&Record) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let shown = crate::untrusted::path(&record.path);
    let r = record.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("taskman-clone-folder".into())
        .spawn(move || {
            let _ = tx.send(f(&r));
        })
        .map_err(|e| format!("couldn't start on {shown}: {e}"))?;
    rx.recv_timeout(limit).unwrap_or_else(|e| match e {
        std::sync::mpsc::RecvTimeoutError::Timeout => Err(format!(
            "{shown} didn't answer within {} seconds, so it's left as it is; is its drive \
             responding?",
            limit.as_secs()
        )),
        std::sync::mpsc::RecvTimeoutError::Disconnected => {
            Err(format!("taskman stopped working on {shown}"))
        }
    })
}

/// The entries of `top` and everything under them, but `skip`: each folder opened to its owner,
/// emptied and removed, anything else unlinked. Walked with a stack of its own, one descriptor
/// held for each level, and no deeper than `DEPTH_LIMIT`; a folder on another file system than
/// `mount` (a mount point inside) stops it rather than being entered.
fn remove_tree(top: &OwnedFd, skip: Option<&OsStr>, mount: Option<u64>) -> io::Result<()> {
    struct Level {
        fd: OwnedFd,
        name: OsString,
        left: Vec<OsString>,
    }
    let mut left = names(top)?;
    left.retain(|n| Some(n.as_os_str()) != skip);
    let mut stack = vec![Level { fd: top.try_clone()?, name: OsString::new(), left }];
    loop {
        let Some(level) = stack.last_mut() else { return Ok(()) };
        let Some(name) = level.left.pop() else {
            let Some(done) = stack.pop() else { return Ok(()) };
            if let Some(up) = stack.last() {
                drop(done.fd);
                unlink_at(&up.fd, &done.name, libc::AT_REMOVEDIR)?;
            }
            continue;
        };
        let at = &stack[stack.len() - 1].fd;
        match open_dir(Some(at), &name) {
            Ok(sub) => {
                if stack.len() > DEPTH_LIMIT {
                    return Err(io::Error::other(format!(
                        "it's more than {DEPTH_LIMIT} folders deep"
                    )));
                }
                if mount.is_some() && mount_id(&sub) != mount {
                    return Err(io::Error::other("another file system is mounted inside it"));
                }
                open_up(&sub)?;
                let left = names(&sub)?;
                stack.push(Level { fd: sub, name, left });
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
                unlink_at(at, &name, 0)?;
                fail_point("tree")?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
}

/// The names in the open folder `dir`, read through a descriptor of their own that's closed again.
fn names(dir: &OwnedFd) -> io::Result<Vec<OsString>> {
    std::fs::read_dir(fd_path(dir))?.map(|e| e.map(|e| e.file_name())).collect()
}

/// Whether `name` in `dir` is a file, not followed if it's a link.
#[cfg(target_os = "linux")]
fn is_file_at(dir: &OwnedFd, name: &OsStr) -> bool {
    let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    crate::jail::open_at(Some(dir), name, flags)
        .and_then(|fd| std::fs::File::from(fd).metadata())
        .is_ok_and(|m| m.is_file())
}

#[cfg(not(target_os = "linux"))]
fn is_file_at(_dir: &OwnedFd, _name: &OsStr) -> bool {
    false
}

/// The mount the open `fd` is on, where the system says (`statx`, Linux 5.8 and later): a
/// device number can't tell, as a btrfs subvolume has one of its own.
#[cfg(target_os = "linux")]
fn mount_id(fd: &OwnedFd) -> Option<u64> {
    // SAFETY: a statx of zeros, which statx fills in.
    let mut sx: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: the path is an empty NUL-terminated string, `fd` is open, `sx` is this frame's.
    let rc = unsafe {
        libc::statx(
            fd.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            libc::STATX_MNT_ID,
            &raw mut sx,
        )
    };
    (rc == 0 && sx.stx_mask & libc::STATX_MNT_ID != 0).then_some(sx.stx_mnt_id)
}

#[cfg(not(target_os = "linux"))]
fn mount_id(_fd: &OwnedFd) -> Option<u64> {
    None
}

/// Opens the folder `dir` to its owner (mode 700), to read and empty.
fn open_up(dir: &OwnedFd) -> io::Result<()> {
    set_mode(dir, 0o700)
}

fn set_mode(dir: &OwnedFd, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(fd_path(dir), std::fs::Permissions::from_mode(mode))
}

/// Writes what's in the open folder `dir` to the disk.
fn sync(dir: &OwnedFd) -> io::Result<()> {
    std::fs::File::open(fd_path(dir))?.sync_all()
}

/// The path that names the open `fd` itself, whatever its folder is called now.
fn fd_path(fd: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

/// Where a test stops a step part-way, as a crash would (`FAIL_AT`).
fn fail_point(at: &'static str) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_AT.with(|f| f.get()) == Some(at) {
        return Err(io::Error::other(format!("stopped at {at}")));
    }
    let _ = at;
    Ok(())
}

#[cfg(test)]
thread_local! {
    static FAIL_AT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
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
#[cfg(target_os = "linux")]
mod tests {
    use super::*;
    use crate::clone::{Action, Found, Identity, Stage, observe, recover};
    use std::os::unix::fs::PermissionsExt;

    /// A Cloning record for a clone at `name` in a scratch folder of its own, with an id of its
    /// own and a sentinel folder beside it that nothing may touch.
    fn record(name: &str) -> Record {
        let root = crate::store::state_dir().join("clone-folder").join(name);
        std::fs::create_dir_all(root.join("sentinel")).unwrap();
        std::fs::write(root.join("sentinel/keep"), "keep").unwrap();
        let real = std::fs::canonicalize(&root).unwrap().join("clone");
        let mut r = crate::clone::tests::record(Stage::Cloning);
        (r.path, r.real, r.identity) = (root.join("clone"), real, None);
        r.id = crate::util::random_hex().unwrap();
        r
    }

    fn sentinel_kept(r: &Record) {
        let keep = r.path.parent().unwrap().join("sentinel/keep");
        assert_eq!(std::fs::read_to_string(keep).unwrap(), "keep");
    }

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn set(p: &std::path::Path, m: u32) {
        std::fs::set_permissions(p, PermissionsExt::from_mode(m)).unwrap();
    }

    /// Runs `f` with the steps stopped at `at`.
    fn stopped_at<T>(at: &'static str, f: impl FnOnce() -> T) -> T {
        FAIL_AT.with(|c| c.set(Some(at)));
        let out = f();
        FAIL_AT.with(|c| c.set(None));
        out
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

    /// A making cut short while the token was written takes away all it made, the half token
    /// too.
    #[test]
    fn a_failed_making_takes_away_what_it_made() {
        let r = record("make-fails");
        let why = stopped_at("token", || make(&r)).unwrap_err();
        assert!(why.contains("stopped at token"), "{why}");
        assert!(!r.path.exists(), "the folder taskman made was left");
        sentinel_kept(&r);
    }

    /// A folder made but not saved is tidied while it holds only what taskman put there; with
    /// anything more, or another token, it's left.
    #[test]
    fn tidies_only_an_empty_folder() {
        let r = record("tidy");
        make(&r).unwrap();
        assert_eq!(tidy(&r), Ok(Gone::Removed));
        assert!(!r.path.exists());
        assert_eq!(tidy(&r), Ok(Gone::NotThere), "nothing there is tidy");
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

    /// A clone is deleted only when it's surely the record's; all of it, even folders a session
    /// closed off, a token made a folder, and links, without following one.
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
        set(&r.path.join("locked/inner"), 0o000);
        set(&r.path.join("locked"), 0o000);
        std::os::unix::fs::symlink(&outside, r.path.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, r.path.join(".git/link")).unwrap();
        // Another record with the same path but no identity, or another token, deletes nothing.
        let unsaved = Record { identity: None, ..r.clone() };
        assert_eq!(delete(&unsaved, At::Path, false), Err(not_ours(&r)));
        let wrong = Record { token: "0000000000000000".into(), ..r.clone() };
        assert_eq!(delete(&wrong, At::Path, true), Err(not_ours(&r)));
        // A session's token made a folder doesn't stop a clone whose birth time says it's ours.
        let token = r.path.join(".git").join(TOKEN_FILE);
        std::fs::remove_file(&token).unwrap();
        std::fs::create_dir_all(token.join("inside")).unwrap();
        set(&r.path, 0o100);
        if r.identity.unwrap().birth.is_some() {
            assert_eq!(delete(&r, At::Path, false), Ok(Gone::Removed));
            assert!(!r.path.exists());
            assert_eq!(delete(&r, At::Path, true), Ok(Gone::NotThere));
        } else {
            assert_eq!(delete(&r, At::Path, false), Err(not_ours(&r)));
            set(&r.path, 0o700);
            std::fs::remove_dir_all(&r.path).unwrap();
        }
        sentinel_kept(&r);
    }

    /// Without a birth time saved, the inode alone doesn't do: the token must be there, also
    /// when the folder is closed off; one that isn't the record's is left closed off as it was.
    #[test]
    fn without_a_birth_time_the_token_decides() {
        let mut r = record("no-birth");
        let made = make(&r).unwrap();
        r.identity = Some(Identity { birth: None, ..made });
        set(&r.path, 0o000);
        let wrong = Record { token: "0000000000000000".into(), ..r.clone() };
        assert_eq!(delete(&wrong, At::Path, false), Err(not_ours(&r)));
        assert_eq!(mode(&r.path), 0, "opened up for a token that isn't there");
        set(&r.path, 0o700);
        assert_eq!(seal(&wrong, At::Path), Err(not_ours(&r)));
        assert_eq!(seal(&r, At::Path), Ok(()));
        assert_eq!(delete(&r, At::Path, false), Ok(Gone::Removed));
        sentinel_kept(&r);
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
        assert_eq!(delete(&r, At::Removing, true), Ok(Gone::Removed));
        assert!(!parent.join(r.removing_name()).exists());
    }

    /// Sealing closes off the folder by identity, at its path or its removal name, also when the
    /// session took its own access away; another folder at the path isn't touched.
    #[test]
    fn seals_only_its_own_folder() {
        let mut r = record("seal");
        r.identity = Some(make(&r).unwrap());
        set(&r.path, 0o100);
        assert_eq!(seal(&r, At::Path), Ok(()));
        assert_eq!(mode(&r.path), 0);
        assert_eq!(seal(&r, At::Path), Ok(()), "closed off again");
        let removing = r.path.parent().unwrap().join(r.removing_name());
        std::fs::rename(&r.path, &removing).unwrap();
        set(&removing, 0o700);
        assert_eq!(seal(&r, At::Removing), Ok(()));
        assert_eq!(mode(&removing), 0);
        assert_eq!(delete(&r, At::Removing, true), Ok(Gone::Removed));
        std::fs::create_dir(&r.path).unwrap();
        assert_eq!(seal(&r, At::Path), Err(not_ours(&r)));
        assert_ne!(mode(&r.path), 0);
    }

    /// A deletion cut short at any step is finished by the next. A clone being made: by deleting
    /// again while its token is there, and by recovery's tidy once it isn't. A session's: closed
    /// off meanwhile, and deleted again, or, without a birth time and with its token gone, kept.
    #[test]
    fn a_deletion_cut_short_is_finished_later() {
        let steps = ["tree", "work", "git", "token", "folder"];
        for (i, at) in steps.into_iter().enumerate() {
            for token in [true, false] {
                let mut r = record(&format!("cut-{i}-{token}"));
                r.identity = Some(make(&r).unwrap());
                std::fs::create_dir_all(r.path.join("src")).unwrap();
                std::fs::write(r.path.join("src/a"), "a").unwrap();
                std::fs::write(r.path.join(".git/HEAD"), "ref: refs/heads/eng-52\n").unwrap();
                let why = stopped_at(at, || delete_now(&r, At::Path, token)).unwrap_err();
                assert!(why.contains(&format!("stopped at {at}")), "{at}: {why}");
                let late = matches!(at, "token" | "folder");
                if token {
                    assert_ne!(mode(&r.path), 0, "{at}: a clone being made closed off");
                    let seen = observe(&r);
                    match recover(&r, true, &seen) {
                        Action::Delete { then_drop: false } if !late => {
                            assert_eq!(delete(&r, At::Path, true), Ok(Gone::Removed), "{at}");
                        }
                        Action::Tidy { then_drop: false } if late => {
                            assert_eq!(tidy(&r), Ok(Gone::Removed), "{at}");
                        }
                        other => panic!("{at}: {other:?} for {seen:?}"),
                    }
                } else {
                    assert_eq!(mode(&r.path), 0, "{at}: left opened up");
                    if r.identity.unwrap().birth.is_none() && late {
                        assert_eq!(delete(&r, At::Path, false), Err(not_ours(&r)), "{at}");
                        set(&r.path, 0o700);
                        std::fs::remove_dir_all(&r.path).unwrap();
                    } else {
                        assert_eq!(delete(&r, At::Path, false), Ok(Gone::Removed), "{at}");
                    }
                }
                assert!(!r.path.exists(), "{at}");
                sentinel_kept(&r);
            }
        }
    }

    /// A tree deeper than a deletion goes is refused, and left closed off, with nothing outside
    /// touched; the caller keeps it.
    #[test]
    fn a_tree_too_deep_is_left() {
        let mut r = record("deep");
        r.identity = Some(make(&r).unwrap());
        // Made level by level through descriptors, as a session's `mkdir -p` would, past the
        // path length a path-based call takes.
        let mut fd = open_dir(None, r.path.as_os_str()).unwrap();
        for _ in 0..DEPTH_LIMIT + 5 {
            mkdir_at(&fd, OsStr::new("d")).unwrap();
            fd = open_dir(Some(&fd), OsStr::new("d")).unwrap();
        }
        drop(fd);
        let why = delete(&r, At::Path, false).unwrap_err();
        assert!(why.contains("folders deep"), "{why}");
        assert_eq!(mode(&r.path), 0);
        sentinel_kept(&r);
        set(&r.path, 0o700);
        std::fs::remove_dir_all(&r.path).unwrap();
    }

    /// A step that doesn't answer in time is given up on, and says so.
    #[test]
    fn a_step_that_hangs_is_given_up_on() {
        let r = record("hang");
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let why = limited(Duration::from_millis(50), &r, move |_| {
            let _ = rx.recv();
            Ok(())
        })
        .unwrap_err();
        drop(tx);
        assert!(why.contains("didn't answer"), "{why}");
    }
}
