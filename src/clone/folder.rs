//! What taskman does to a clone's folder on the host: makes it, tidies it, deletes it and closes
//! it off. All of it goes through descriptors opened without following a link, from the record's
//! resolved parent (`Record::real`), which `check_path` found no one else can change. The folder
//! itself is the session's to write once it has run, so nothing here goes by its path past the
//! parent, and nothing is deleted or closed off until its identity is the record's, and where that
//! alone can't tell (no birth time saved, or a clone still being made) its token too. Linux only,
//! as sandboxed sessions are: elsewhere a folder can't be opened for its path alone, and one a
//! session took its own access to couldn't be opened at all.

use super::{At, Identity, Record, TOKEN_FILE, identity, open_dir};
use std::collections::BTreeMap;
use std::ffi::{CString, OsStr, OsString};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// How long closing off or tidying a folder may take: a look at a few entries.
const QUICK_LIMIT: Duration = Duration::from_secs(30);

/// How long deleting a clone may take: every file of a checkout.
const DELETE_LIMIT: Duration = Duration::from_secs(30 * 60);

/// How many names of a folder a deletion holds at a time: it reads more as it removes them, so a
/// folder with millions of entries doesn't fill the memory.
const BATCH: usize = 256;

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

/// The records a step is under way for, by id and folder: one step at a time for each, a step
/// given up on included (`limited`), which runs until it ends all the same.
static WORKING: Mutex<BTreeMap<(String, PathBuf), &'static str>> = Mutex::new(BTreeMap::new());

/// A step under way for a record: `working`'s mark, taken off when it's dropped.
pub struct Working((String, PathBuf));

impl Drop for Working {
    fn drop(&mut self) {
        WORKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&self.0);
    }
}

/// Marks a step under way for `record`, `doing` what's said of it ("deleting"), for as long as
/// the mark is held; Err, starting nothing, while another is (one given up on that's still running
/// too), saying which. Keyed by the folder as well as the id, which tests share. The holder takes
/// no other step on the record meanwhile (`make`, `tidy`, `delete`, `seal`): it would be refused.
pub fn working(record: &Record, doing: &'static str) -> Result<Working, String> {
    let key = (record.id.clone(), record.real.clone());
    let mut w = WORKING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(under_way) = w.get(&key) {
        return Err(format!(
            "taskman is still {under_way} {}; try again once that's done, or restart taskman if \
             it never ends (a drive that stopped answering holds it up)",
            crate::untrusted::path(&record.path)
        ));
    }
    w.insert(key.clone(), doing);
    Ok(Working(key))
}

/// The record's folder at `at`, to show.
fn shown_at(record: &Record, at: At) -> String {
    crate::untrusted::path(&record.path.with_file_name(name_at(record, at))).to_string()
}

/// Why the folder `shown` couldn't be opened: something else is there (a link, a file), or the
/// error as it came (a drive that fails, a folder that can't be read).
fn unopened(record: &Record, shown: &str, e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(libc::ENOTDIR | libc::ELOOP) => not_ours(record),
        _ => format!("couldn't open {shown}: {e}"),
    }
}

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

fn name_at(record: &Record, at: At) -> OsString {
    match at {
        At::Path => name(record).to_os_string(),
        At::Removing => record.removing_name().into(),
    }
}

/// Makes the record's folder, its `.git` and the token in it, each new (never one that was
/// there) and through the one before, and on the disk before it says so: the folder's identity,
/// which the caller saves before anything else goes in. What it made is taken away again when a
/// step fails. Given up on after `QUICK_LIMIT`, as the other steps are: one given up on may make
/// the folder still, which recovery tidies, as its identity wasn't saved.
pub fn make(record: &Record) -> Result<Identity, String> {
    limited(QUICK_LIMIT, record, "making", make_now)
}

fn make_now(record: &Record) -> Result<Identity, String> {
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
        undo_made(record, &parent);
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

/// Takes away the record's folder at `at` only when it holds nothing but what taskman puts there
/// first, its `.git` with the record's token in it, and only on that token: recovery never removes
/// a folder anything else is in (a session's work, a clone cut short, someone else's files), nor
/// an empty one without the token, which could be anyone's. Where an identity is saved, the
/// folder's must be it too. At its removal name, opened up to be read, as a deletion leaves it
/// closed off, and closed off again when it stays. Err, the folder left as it is, otherwise:
/// `not_ours` without the token, `super::holds` with more in it.
pub fn clear(record: &Record, at: At, retry: bool) -> Result<Gone, String> {
    limited(QUICK_LIMIT, record, "clearing", move |r| clear_now(r, at, retry))
}

fn clear_now(record: &Record, at: At, retry: bool) -> Result<Gone, String> {
    let shown = shown_at(record, at);
    let name = name_at(record, at);
    // A parent that isn't there may be a drive that isn't mounted: not proof of anything.
    let parent = parent(record)
        .map_err(|e| format!("couldn't open the folder of {shown}: {e}; is its drive mounted?"))?;
    let dir = match open_dir(Some(&parent), &name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Gone::NotThere),
        d => d.map_err(|e| unopened(record, &shown, &e))?,
    };
    let theirs = super::not_ours(record, retry);
    if let Some(saved) = record.identity
        && !identity(&dir).is_ok_and(|now| super::same(&saved, &now))
    {
        return Err(theirs);
    }
    let removing = matches!(at, At::Removing);
    if removing {
        let _ = open_up(&dir);
    }
    let git = open_dir(Some(&dir), OsStr::new(".git")).ok();
    // Closed off again, through the folders as opened, when it stays: at taskman's own name, so
    // no identity to check.
    let stays = |why: String| {
        if removing {
            if let Some(git) = &git {
                let _ = set_mode(git, 0);
            }
            let _ = set_mode(&dir, 0);
        }
        Err(why)
    };
    let Some(git) = &git else { return stays(theirs) };
    if removing {
        let _ = open_up(git);
    }
    if !super::holds_token(&dir, &record.token) {
        return stays(theirs);
    }
    let only = |d: &OwnedFd, n: &str| names(d, None).is_ok_and(|all| all == [OsStr::new(n)]);
    if !only(&dir, ".git") || !only(git, TOKEN_FILE) {
        return stays(super::holds(record, retry));
    }
    let gone = unlink_at(git, OsStr::new(TOKEN_FILE), 0)
        .and_then(|()| unlink_at(&dir, OsStr::new(".git"), libc::AT_REMOVEDIR))
        .and_then(|()| unlink_at(&parent, &name, libc::AT_REMOVEDIR));
    gone.map(|()| Gone::Removed).map_err(|e| format!("couldn't take away {shown}: {e}"))
}

/// Takes away what `make` made of the record's folder a moment ago, its token gone already, when a
/// step of it failed: each part only while empty.
fn undo_made(record: &Record, parent: &OwnedFd) {
    if let Ok(dir) = open_dir(Some(parent), name(record)) {
        let _ = unlink_at(&dir, OsStr::new(".git"), libc::AT_REMOVEDIR);
        let _ = unlink_at(parent, name(record), libc::AT_REMOVEDIR);
    }
}

/// Deletes the record's folder at `at` once it's surely the record's (`surely_ours`; with
/// `token`, its token is asked for whatever the identity says, as for a clone being made):
/// everything in it, each folder opened to its owner first (a session's `chmod 000` doesn't stop
/// it), no link followed and no other file system entered, and the token last, so a deletion
/// cut short is still taskman's to finish. One that fails is left closed off (mode 000), unless
/// it's a clone being made (`token`): no session has had that one, and recovery reads its token.
pub fn delete(record: &Record, at: At, token: bool) -> Result<Gone, String> {
    limited(DELETE_LIMIT, record, "deleting", move |r| delete_now(r, at, token))
}

fn delete_now(record: &Record, at: At, token: bool) -> Result<Gone, String> {
    let shown = shown_at(record, at);
    let name = name_at(record, at);
    let parent = parent(record)
        .map_err(|e| format!("couldn't open the folder of {shown}: {e}; is its drive mounted?"))?;
    let dir = match open_dir(Some(&parent), &name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Gone::NotThere),
        d => d.map_err(|e| unopened(record, &shown, &e))?,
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
    let mount = mount_id(top)?;
    open_up(top)?;
    remove_tree(top, Some(OsStr::new(".git")), mount)?;
    fail_point("work")?;
    match open_dir(Some(top), OsStr::new(".git")) {
        Ok(git) => {
            if mount_id(&git)? != mount {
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
    limited(QUICK_LIMIT, record, "closing off", move |r| seal_now(r, at))
}

fn seal_now(record: &Record, at: At) -> Result<(), String> {
    let shown = shown_at(record, at);
    let parent = parent(record)
        .map_err(|e| format!("couldn't open the folder of {shown}: {e}; is its drive mounted?"))?;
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
/// answering (a hung network mount) holds up nothing else. A step given up on may still finish
/// later, so what it did is read again before going by it (`observe`), and until it ends no other
/// step starts on the record (`working`).
fn limited<T: Send + 'static>(
    limit: Duration,
    record: &Record,
    doing: &'static str,
    f: impl FnOnce(&Record) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let shown = crate::untrusted::path(&record.path);
    let working = working(record, doing)?;
    let r = record.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("taskman-clone-folder".into())
        .spawn(move || {
            let done = f(&r);
            // Off before the answer, so the caller's next step on the record can start.
            drop(working);
            let _ = tx.send(done);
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
/// and a `BATCH` of names held for each level, and no deeper than `DEPTH_LIMIT`; a folder on
/// another file system than `mount` (a mount point inside) stops it rather than being entered.
fn remove_tree(top: &OwnedFd, skip: Option<&OsStr>, mount: u64) -> io::Result<()> {
    struct Level {
        fd: OwnedFd,
        name: OsString,
        left: Vec<OsString>,
    }
    let left = names(top, skip)?;
    let mut stack = vec![Level { fd: top.try_clone()?, name: OsString::new(), left }];
    loop {
        let skip = if stack.len() == 1 { skip } else { None };
        let Some(level) = stack.last_mut() else { return Ok(()) };
        if level.left.is_empty() {
            // Those read are gone, so what's read now is what's left.
            level.left = names(&level.fd, skip)?;
        }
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
                if mount_id(&sub)? != mount {
                    return Err(io::Error::other("another file system is mounted inside it"));
                }
                open_up(&sub)?;
                stack.push(Level { fd: sub, name, left: Vec::new() });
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

/// Up to `BATCH` names in the open folder `dir`, but `skip`, read through a descriptor of their
/// own that's closed again.
fn names(dir: &OwnedFd, skip: Option<&OsStr>) -> io::Result<Vec<OsString>> {
    let read = std::fs::read_dir(fd_path(dir))?.map(|e| e.map(|e| e.file_name()));
    read.filter(|n| n.as_ref().map_or(true, |n| Some(n.as_os_str()) != skip)).take(BATCH).collect()
}

/// Whether `name` in `dir` is a file, not followed if it's a link.
fn is_file_at(dir: &OwnedFd, name: &OsStr) -> bool {
    let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    crate::jail::open_at(Some(dir), name, flags)
        .and_then(|fd| std::fs::File::from(fd).metadata())
        .is_ok_and(|m| m.is_file())
}

/// The mount the open `fd` is on, where the system says (`statx`, Linux 5.8 and later), else its
/// device (`mount_of`).
fn mount_id(fd: &OwnedFd) -> io::Result<u64> {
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
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(mount_of(&sx))
}

/// The mount `sx` is on, or before Linux 5.8, which doesn't say, its device. Where a device
/// can't tell a mount (a bind mount of the same file system) that lets a deletion in; where it
/// tells more than one (a btrfs subvolume has a device of its own), it stops one that needn't.
fn mount_of(sx: &libc::statx) -> u64 {
    if sx.stx_mask & libc::STATX_MNT_ID != 0 {
        sx.stx_mnt_id
    } else {
        (u64::from(sx.stx_dev_major) << 32) | u64::from(sx.stx_dev_minor)
    }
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

/// Where a test stops a step part-way, as a crash would (`FAIL_AT`). The mark is the test
/// thread's own, so it reaches only a step run on that thread (`delete_now`), never one through
/// `limited`, which runs it on a thread of its own.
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
mod tests {
    use super::*;
    use crate::clone::{Action, Device, Found, Identity, Stage, observe, recover};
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
        let why = stopped_at("token", || make_now(&r)).unwrap_err();
        assert!(why.contains("stopped at token"), "{why}");
        assert!(!r.path.exists(), "the folder taskman made was left");
        sentinel_kept(&r);
    }

    /// Recovery takes a folder away only on its token, and only while it holds nothing but what
    /// taskman put there first. One with more in it (work, a clone cut short) is kept, token and
    /// all, as is one with another token or none: an unrelated empty folder, or one with an
    /// unrelated empty `.git` and a file beside it.
    #[test]
    fn clears_only_what_taskman_put_there() {
        let r = record("clear");
        make(&r).unwrap();
        assert_eq!(clear(&r, At::Path, true), Ok(Gone::Removed));
        assert!(!r.path.exists());
        assert_eq!(clear(&r, At::Path, true), Ok(Gone::NotThere), "nothing there is clear");
        let saved = Record { identity: Some(make(&r).unwrap()), ..r.clone() };
        assert_eq!(clear(&saved, At::Path, true), Ok(Gone::Removed), "with its identity");
        for (at, retry) in [("work.txt", true), (".git/HEAD", false)] {
            make(&r).unwrap();
            std::fs::write(r.path.join(at), "the user's").unwrap();
            assert_eq!(clear(&r, At::Path, retry), Err(super::super::holds(&r, retry)), "{at}");
            assert!(r.path.join(at).exists() && r.path.join(".git").join(TOKEN_FILE).exists());
            std::fs::remove_dir_all(&r.path).unwrap();
        }
        let other = record("clear-token");
        make(&Record { token: "0000000000000000".into(), ..other.clone() }).unwrap();
        assert_eq!(clear(&other, At::Path, true), Err(not_ours(&other)), "another's token");
        assert!(other.path.join(".git").join(TOKEN_FILE).exists());
        let empty = record("clear-empty");
        std::fs::create_dir(&empty.path).unwrap();
        assert_eq!(clear(&empty, At::Path, true), Err(not_ours(&empty)));
        assert!(empty.path.is_dir(), "an empty folder that isn't taskman's went");
        std::fs::create_dir(empty.path.join(".git")).unwrap();
        std::fs::write(empty.path.join("notes"), "").unwrap();
        assert_eq!(clear(&empty, At::Path, false), Err(super::super::not_ours(&empty, false)));
        assert!(empty.path.join(".git").is_dir() && empty.path.join("notes").exists());
        // Its identity saved, and another folder there: kept, token or not.
        let moved = Record { identity: Some(make(&r).unwrap()), ..r.clone() };
        std::fs::rename(&r.path, r.path.with_file_name("moved")).unwrap();
        make(&r).unwrap();
        assert_eq!(clear(&moved, At::Path, true), Err(not_ours(&r)));
        assert!(r.path.join(".git").join(TOKEN_FILE).exists());
        sentinel_kept(&r);
        // A parent that isn't there may be a drive that isn't mounted: not "nothing there".
        let gone = Record { real: r.real.join("nowhere/clone"), ..r.clone() };
        assert!(clear(&gone, At::Path, true).unwrap_err().contains("is its drive mounted"));
    }

    /// A folder that can't be opened says why, rather than that it isn't taskman's.
    #[test]
    fn an_unreadable_parent_says_so() {
        let mut r = record("unreadable");
        r.identity = Some(make(&r).unwrap());
        let parent = r.real.parent().unwrap().to_path_buf();
        set(&parent, 0o000);
        let deleted = delete(&r, At::Path, false);
        let cleared = clear(&r, At::Path, true);
        set(&parent, 0o700);
        for why in [deleted.unwrap_err(), cleared.unwrap_err()] {
            assert!(why.contains("couldn't open") && why.contains("ermission denied"), "{why}");
        }
        assert_eq!(delete(&r, At::Path, false), Ok(Gone::Removed));
    }

    /// A folder with more entries than are read at a time is deleted whole, its folders too.
    #[test]
    fn deletes_more_than_a_batch() {
        let mut r = record("many");
        r.identity = Some(make(&r).unwrap());
        for dir in [r.path.clone(), r.path.join("sub"), r.path.join(".git/objects")] {
            std::fs::create_dir_all(&dir).unwrap();
            for n in 0..BATCH * 2 + 3 {
                std::fs::write(dir.join(format!("f{n}")), "").unwrap();
            }
        }
        assert_eq!(delete(&r, At::Path, true), Ok(Gone::Removed));
        assert!(!r.path.exists());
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

    /// The folder made is seen with its device in this boot. Saved as on another device in this
    /// boot (a mount over the path), it isn't the record's: neither seen as ours nor deleted. As
    /// seen in another boot, the device isn't compared: the inode, birth time and token decide.
    #[test]
    fn a_folder_on_another_device_in_this_boot_isnt_the_records() {
        let mut r = record("device");
        let made = make(&r).unwrap();
        let device = made.device.expect("this boot's id can't be read");
        r.identity =
            Some(Identity { device: Some(Device { dev: device.dev + 1, ..device }), ..made });
        let found = observe(&r).at_path;
        assert!(!matches!(found, Found::Ours { .. }), "{found:?}");
        assert_eq!(delete(&r, At::Path, false), Err(not_ours(&r)));
        let other_boot = [device.boot[0] ^ 1, device.boot[1]];
        r.identity = Some(Identity {
            device: Some(Device { dev: device.dev + 1, boot: other_boot }),
            ..made
        });
        let found = observe(&r).at_path;
        assert!(matches!(found, Found::Ours { token: true, .. }), "{found:?}");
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

    /// A deletion cut short at any step. A clone being made's: recovery takes away only what
    /// holds nothing but its token, and keeps the rest, as it never removes a folder anything else
    /// is in, nor one without its token. A session's: closed off meanwhile, and deleted again, or,
    /// without a birth time and with its token gone, kept.
    #[test]
    fn a_deletion_cut_short_is_finished_or_kept() {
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
                    match (at, recover(&r, true, &seen)) {
                        ("git", Action::Clear { then_drop: false }) => {
                            assert_eq!(clear(&r, At::Path, true), Ok(Gone::Removed), "{at}");
                        }
                        ("tree" | "work", Action::Clear { then_drop: false }) => {
                            let held = super::super::holds(&r, true);
                            assert_eq!(clear(&r, At::Path, true), Err(held), "{at}");
                            assert!(r.path.join(".git").join(TOKEN_FILE).exists(), "{at}");
                            std::fs::remove_dir_all(&r.path).unwrap();
                        }
                        (_, Action::Retry { why: Some(_) }) if late => {
                            assert_eq!(clear(&r, At::Path, true), Err(not_ours(&r)), "{at}");
                            assert!(r.path.is_dir(), "{at}");
                            std::fs::remove_dir_all(&r.path).unwrap();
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

    /// A folder at its removal name, which only an earlier build made, is taken away as at its
    /// path: on its token, holding nothing more. Otherwise it's kept, closed off again, the folder
    /// and its `.git`.
    #[test]
    fn a_removal_left_by_an_earlier_build_is_cleared_only_when_empty() {
        let removed = |r: &Record| r.path.with_file_name(r.removing_name());
        let r = record("removing-empty");
        let r = Record { identity: Some(make(&r).unwrap()), ..r };
        std::fs::rename(&r.path, removed(&r)).unwrap();
        set(&removed(&r).join(".git"), 0);
        set(&removed(&r), 0);
        assert_eq!(clear(&r, At::Removing, false), Ok(Gone::Removed));
        assert!(!removed(&r).exists());
        sentinel_kept(&r);
        for left in ["a", ".git/b"] {
            let r = record(&format!("removing-{}", left.len()));
            let r = Record { identity: Some(make(&r).unwrap()), ..r };
            std::fs::write(r.path.join(left), "a").unwrap();
            std::fs::rename(&r.path, removed(&r)).unwrap();
            set(&removed(&r).join(".git"), 0);
            set(&removed(&r), 0);
            assert_eq!(clear(&r, At::Removing, false), Err(super::super::holds(&r, false)));
            assert_eq!(mode(&removed(&r)), 0);
            set(&removed(&r), 0o700);
            assert_eq!(mode(&removed(&r).join(".git")), 0);
            set(&removed(&r).join(".git"), 0o700);
            assert!(removed(&r).join(left).exists());
            std::fs::remove_dir_all(removed(&r)).unwrap();
        }
    }

    /// A deletion doesn't go into another file system mounted inside the folder: it stops there,
    /// and what's on it is kept. Run again in a user and mount namespace of its own
    /// (`unshare -Urm`), where a test can mount a tmpfs without root; skipped, saying so, where
    /// one can't be made.
    #[test]
    fn a_mount_inside_stops_a_deletion() {
        const INSIDE: &str = "TASKMAN_TEST_IN_MOUNT_NAMESPACE";
        if std::env::var_os(INSIDE).is_some() {
            // Never in the system's own mount table (the variable set by hand as root, say): only
            // in a user namespace of its own, where a mount can succeed only in a mount namespace
            // that namespace owns. The first one's map is the identity over every id.
            let map = std::fs::read_to_string("/proc/self/uid_map").unwrap();
            let first = map.split_whitespace().eq(["0", "0", "4294967295"]);
            assert!(!first, "not in a user namespace of its own: {map}");
            let mut r = record("mount");
            r.identity = Some(make(&r).unwrap());
            let sub = r.path.join("sub");
            std::fs::create_dir(&sub).unwrap();
            let at = CString::new(sub.as_os_str().as_bytes()).unwrap();
            // SAFETY: NUL-terminated strings that outlive the call, and no data.
            let rc = unsafe {
                libc::mount(c"none".as_ptr(), at.as_ptr(), c"tmpfs".as_ptr(), 0, std::ptr::null())
            };
            assert_eq!(rc, 0, "{}", io::Error::last_os_error());
            std::fs::write(sub.join("kept"), "kept").unwrap();
            let why = delete(&r, At::Path, false).unwrap_err();
            assert!(why.contains("another file system is mounted inside it"), "{why}");
            assert!(sub.join("kept").exists());
            // SAFETY: as above.
            assert_eq!(unsafe { libc::umount2(at.as_ptr(), 0) }, 0);
            set(&r.path, 0o700);
            std::fs::remove_dir_all(&r.path).unwrap();
            return;
        }
        let can = std::process::Command::new("unshare").args(["-Urm", "true"]).output();
        if !can.is_ok_and(|o| o.status.success()) {
            // On CI it must run, or it would pass having tested nothing.
            assert!(std::env::var_os("CI").is_none(), "no user namespace can be made on CI");
            eprintln!("note: no user namespace can be made here, so no mount was tried");
            return;
        }
        let out = std::process::Command::new("unshare")
            .arg("-Urm")
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "clone::folder::tests::a_mount_inside_stops_a_deletion"])
            .args(["--test-threads=1", "--nocapture"])
            .env(INSIDE, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Where the system doesn't say which mount a folder is on (Linux before 5.8), its device
    /// stands in.
    #[test]
    fn a_device_stands_in_for_a_mount() {
        // SAFETY: a statx of zeros is a valid one.
        let mut sx: libc::statx = unsafe { std::mem::zeroed() };
        (sx.stx_dev_major, sx.stx_dev_minor, sx.stx_mnt_id) = (8, 1, 42);
        assert_eq!(mount_of(&sx), (8 << 32) | 1);
        sx.stx_mask = libc::STATX_MNT_ID;
        assert_eq!(mount_of(&sx), 42);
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

    /// A step that doesn't answer in time is given up on, and says so. Until it ends, every step
    /// on the record is refused, starting nothing (each goes through `limited` or `working`);
    /// then they go on.
    #[test]
    fn a_step_that_hangs_is_given_up_on() {
        let mut r = record("hang");
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let (ended, end) = std::sync::mpsc::channel::<()>();
        let why = limited(Duration::from_millis(50), &r, "deleting", move |_| {
            let _ = rx.recv();
            let _ = ended.send(());
            Ok(())
        })
        .unwrap_err();
        assert!(why.contains("didn't answer"), "{why}");
        let busy = |why: String| {
            assert!(why.contains("still deleting") && why.contains("restart taskman"), "{why}");
        };
        busy(make(&r).unwrap_err());
        assert!(!r.path.exists(), "make started");
        busy(clear(&r, At::Path, true).unwrap_err());
        busy(delete(&r, At::Path, true).unwrap_err());
        busy(seal(&r, At::Path).unwrap_err());
        // Another record's steps aren't held up.
        let mut other = record("hang-other");
        other.identity = Some(make(&other).unwrap());
        assert_eq!(delete(&other, At::Path, true), Ok(Gone::Removed));
        drop(tx);
        end.recv_timeout(Duration::from_secs(10)).unwrap();
        // The mark goes once the thread is done with it.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let made = loop {
            match make(&r) {
                Err(why) if why.contains("still deleting") => {
                    assert!(std::time::Instant::now() < deadline, "the mark stayed");
                    std::thread::yield_now();
                }
                made => break made,
            }
        };
        r.identity = Some(made.unwrap());
        assert_eq!(delete(&r, At::Path, true), Ok(Gone::Removed));
    }
}
