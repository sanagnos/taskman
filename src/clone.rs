//! A sandboxed session's clone: its own repository, made from the user's, in a folder of its own
//! outside every project, which only that session writes. Each clone has one record in
//! `tickets.json` (`Record`), saved in the same save as the ticket that points at it by the
//! record's id. The record is what taskman goes by, never the folder, which the session can make
//! look like anything: where the clone is (as written and resolved), the token and identity that
//! prove a folder there is taskman's, the branch it's made on, and its stage.
//!
//! - Only the UI thread writes records; workers report back as a `Msg` with the record's id.
//! - A stage change is saved before the step it allows.
//! - What happens to each record after a crash is decided by `recover`, a pure function of the
//!   saved records and what's at each path (`observe`).
//! - No git of taskman's runs at or under a record's path on the host (`allowed`).

use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
#[cfg(not(test))]
use std::sync::Mutex;

/// The file in a clone's `.git` that holds its record's token: made by taskman right after the
/// folder, before anything is cloned into it.
pub const TOKEN_FILE: &str = "taskman-token";

/// Where a clone's refs live in the user's repository: `refs/taskman/<id>/import` and
/// `refs/taskman/<id>/set`.
pub const REFS: &str = "refs/taskman/";

/// One clone, as `tickets.json` saves it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Record {
    /// 16 random hex digits: names its refs and quarantine folders, so no two records share one.
    pub id: String,
    /// The ticket it's for, which points back by `id`.
    pub owner: Owner,
    /// The clone's folder, absolute, as written.
    pub path: PathBuf,
    /// The same, its parent resolved: what the guard and the checks compare too.
    pub real: PathBuf,
    /// 16 random hex digits, fresh for each attempt at the clone, saved before the folder is
    /// made and written into it (`TOKEN_FILE`) right after.
    pub token: String,
    /// The folder's identity, saved once it's made and before anything is cloned into it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    /// The branch it's made on: what every fetch and close of it imports to, whatever the
    /// ticket's branch is said to be later.
    pub branch: String,
    /// The repository's default branch when the record was made.
    pub default: String,
    /// The commit the branch is made at or found at, saved before the branch is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// The name of the session's temporary folder, once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp: Option<String>,
    pub stage: Stage,
    /// For a kept clone: whether its folder has been closed off (mode 000).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sealed: bool,
    #[serde(flatten)]
    pub extra: crate::store::Extra,
}

/// The ticket a record is for: its project's main checkout and its key (`Ticket::is`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Owner {
    pub repo: PathBuf,
    pub key: String,
    #[serde(flatten)]
    pub extra: crate::store::Extra,
}

/// What tells a clone's folder from any other at the same path: its device and inode, and its
/// birth time where the file system gives one (`statx`), which a new folder on a reused inode
/// doesn't share.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birth: Option<(i64, u32)>,
}

/// Where a record is in its life (docs/design.md, "Sandboxed sessions' clones").
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// The branch is known and the path taken; nothing is made yet.
    Reserved,
    /// The branch and folder are being made, and the clone into it.
    Cloning,
    /// The clone is finished: its session may start.
    Ready,
    /// Its ticket is closing: its work is fetched and checked, and the folder removed or kept.
    Closing,
    /// Its folder was kept, holding work that isn't in the user's repository, or a program still
    /// using it.
    Kept,
    /// Its ticket closed while it was being cloned.
    Abandoned,
}

impl Record {
    /// A new record, Reserved, for `owner`'s clone at `path` on `branch`: with a fresh id and
    /// token, and its path resolved, which needs its parent to be there. The path's checks are
    /// `check_path`'s.
    pub fn reserve(
        owner: Owner,
        path: &Path,
        branch: &str,
        default: &str,
    ) -> Result<Record, String> {
        let real = resolved(path)?;
        let fresh = |what: &str| {
            crate::util::random_hex().map_err(|e| format!("couldn't make the clone's {what}: {e}"))
        };
        Ok(Record {
            id: fresh("id")?,
            owner,
            path: path.to_path_buf(),
            real,
            token: fresh("token")?,
            identity: None,
            branch: branch.to_string(),
            default: default.to_string(),
            start: None,
            temp: None,
            stage: Stage::Reserved,
            sealed: false,
            extra: crate::store::Extra::new(),
        })
    }

    /// The record's ref `name` in the user's repository (`REFS`).
    pub fn reference(&self, name: &str) -> String {
        format!("{REFS}{}/{name}", self.id)
    }

    /// The name the folder is renamed to while it's being removed.
    pub fn removing_name(&self) -> String {
        format!(".taskman-removing-{}", self.id)
    }

    /// Whether `p` is the clone's folder or inside it, as written or resolved.
    pub fn holds(&self, p: &Path) -> bool {
        p.starts_with(&self.path) || p.starts_with(&self.real)
    }
}

/// `path` with its parent resolved. Err when it isn't absolute, has no name, or its parent isn't
/// there (no folder is made for it: a parent on a drive that isn't mounted would otherwise be
/// made on the disk underneath).
pub fn resolved(path: &Path) -> Result<PathBuf, String> {
    let shown = crate::untrusted::path(path);
    if !path.is_absolute() {
        return Err(format!("{shown} isn't a full path"));
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(format!("{shown} has no folder name"));
    };
    if name == ".." || name == "." {
        return Err(format!("{shown} doesn't name a folder of its own"));
    }
    let parent = std::fs::canonicalize(parent).map_err(|_| {
        format!("{} isn't there; is its drive mounted?", crate::untrusted::path(parent))
    })?;
    Ok(parent.join(name))
}

/// Whether one of the two paths is the other or inside it.
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Why a clone can't go at `path` (resolved: `real`), if so:
/// - another record has the path, one around it or one inside it, as written or resolved, or
///   something is at it already;
/// - it's at or inside a project's folder or git folder, or one is inside it;
/// - it's on a Windows drive (`drives`);
/// - a folder on the way to it is one someone else could change (`safe_path`).
///
/// Checked when the record is made and again before its folder is.
pub fn check_path(
    path: &Path,
    real: &Path,
    records: &[Record],
    projects: &[PathBuf],
    drives: &[PathBuf],
) -> Result<(), String> {
    check_path_with(path, real, records, projects, drives, safe_path)
}

fn check_path_with(
    path: &Path,
    real: &Path,
    records: &[Record],
    projects: &[PathBuf],
    drives: &[PathBuf],
    safe: impl Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let shown = crate::untrusted::path(path);
    for r in records {
        if [&r.path, &r.real].iter().any(|p| overlap(p, path) || overlap(p, real)) {
            return Err(format!(
                "{shown} is taken: another sandboxed ticket's clone is at {}",
                crate::untrusted::path(&r.path)
            ));
        }
    }
    for repo in projects {
        let mut folders = vec![repo.clone(), repo.join(".git")];
        folders.extend(std::fs::canonicalize(repo).ok());
        folders.extend(std::fs::canonicalize(repo.join(".git")).ok());
        if folders.iter().any(|f| overlap(f, path) || overlap(f, real)) {
            return Err(format!(
                "{shown} can't hold a clone: it's at, in or around the project at {}",
                crate::untrusted::path(repo)
            ));
        }
    }
    if drives.iter().any(|d| path.starts_with(d) || real.starts_with(d)) {
        return Err(format!("{shown} is on a Windows drive, where clones can't go"));
    }
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => return Err(format!("{shown} is already there")),
        Err(e) => return Err(format!("couldn't look at {shown}: {e}")),
    }
    let parent = real.parent().ok_or_else(|| format!("{shown} has no parent folder"))?;
    safe(parent)
}

/// Why folder `p` (resolved), or one on the way to it from `/`, could be changed by someone else,
/// if so: each must be owned by root or the user, and not writable by its group or others unless
/// it's sticky (`/tmp`), as ssh judges a key's folder. A group-writable folder counts as one
/// others can write.
pub fn safe_path(p: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid reads no memory and can't fail.
    let me = unsafe { libc::getuid() };
    let mut at = PathBuf::new();
    for part in p.components() {
        at.push(part);
        let m = std::fs::symlink_metadata(&at)
            .map_err(|e| format!("couldn't look at {}: {e}", crate::untrusted::path(&at)))?;
        if let Some(why) = unsafe_folder(m.is_dir(), m.uid(), m.mode(), me) {
            return Err(format!("{} {why}", crate::untrusted::path(&at)));
        }
    }
    Ok(())
}

/// Why a folder on the way to a clone, owned by `uid` with `mode`, is one someone else could
/// change, if so (`safe_path`), the user being `me`.
fn unsafe_folder(dir: bool, uid: u32, mode: u32, me: u32) -> Option<&'static str> {
    if !dir {
        Some("isn't a folder")
    } else if uid != 0 && uid != me {
        Some("is someone else's, so a clone can't go in it")
    } else if mode & 0o022 != 0 && mode & 0o1000 == 0 {
        Some(
            "can be written by others, so a clone can't go in it; take their write access away \
             (chmod go-w), or choose another folder",
        )
    } else {
        None
    }
}

/// What's at a record's path, and at its removal name, as `observe` found it.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// Nothing.
    Absent,
    /// A folder whose identity is the record's; `token`: its `.git` holds the record's token.
    Ours { token: bool },
    /// Something whose identity isn't the record's, or a record with none saved found something.
    Other,
    /// It couldn't be looked at (a drive gone, a time limit).
    Unknown(String),
}

/// What `observe` found for one record.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub at_path: Found,
    pub removing: Found,
}

/// What recovery does with a record (`recover`).
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Nothing: it's as it should be.
    Keep,
    /// Drop the record.
    Drop,
    /// Back to Reserved, with a fresh token, to be made again; `why` when something was left.
    Retry { why: Option<String> },
    /// Delete the folder (its identity checked again as it's done), then retry or drop.
    Delete { then_drop: bool },
    /// Only tidy an empty folder (no identity was saved), then retry or drop.
    Tidy { then_drop: bool },
    /// Finish removing `.taskman-removing-<id>`, then drop the record.
    FinishRemoving,
    /// To Closing: its ticket is gone.
    Close,
    /// To Kept; `seal` when its folder is there and is the record's.
    Kept { seal: bool, why: String },
    /// Close off a kept folder that isn't yet.
    Seal,
    /// Leave it, and use it for nothing this run: what's at its path couldn't be told.
    Wait(String),
}

/// What recovery does with each record, from what's saved and what's at its path: `owned`, its
/// ticket is listed and points at it; `seen`, what `observe` found. Pure, so every way through it
/// is tested.
pub fn recover(record: &Record, owned: bool, seen: &Seen) -> Action {
    let unknown = |f: &Found| match f {
        Found::Unknown(why) => Some(why.clone()),
        _ => None,
    };
    match record.stage {
        Stage::Reserved if owned => Action::Keep,
        Stage::Reserved => Action::Drop,
        Stage::Cloning | Stage::Abandoned => {
            let then_drop = !owned || record.stage == Stage::Abandoned;
            if let Some(why) = unknown(&seen.at_path) {
                return Action::Wait(why);
            }
            match (&seen.at_path, record.identity.is_some()) {
                (Found::Absent, _) if then_drop => Action::Drop,
                (Found::Absent, _) => Action::Retry { why: None },
                (Found::Ours { token: true }, true) => Action::Delete { then_drop },
                (_, false) => Action::Tidy { then_drop },
                _ if then_drop => Action::Drop,
                _ => Action::Retry {
                    why: Some(format!(
                        "a folder is at {} that taskman can't tell is its own; move it, and \
                         press Enter to try again",
                        crate::untrusted::path(&record.path)
                    )),
                },
            }
        }
        Stage::Ready if owned => Action::Keep,
        Stage::Ready => Action::Close,
        Stage::Closing => {
            if let Some(why) = unknown(&seen.removing).or_else(|| unknown(&seen.at_path)) {
                return Action::Wait(why);
            }
            match (&seen.removing, &seen.at_path) {
                (Found::Ours { .. }, _) => Action::FinishRemoving,
                (_, Found::Ours { token }) => Action::Kept {
                    seal: sealable(record, *token),
                    why: "taskman stopped while closing it; check it again or delete it".into(),
                },
                (_, Found::Other) => Action::Kept {
                    seal: false,
                    why: "taskman stopped while closing it, and the folder there isn't the one \
                          it made"
                        .into(),
                },
                _ => Action::Kept {
                    seal: false,
                    why: "its folder isn't there; if it's on a drive that isn't mounted, it's \
                          the session's folder, not closed off"
                        .into(),
                },
            }
        }
        Stage::Kept if record.sealed => Action::Keep,
        Stage::Kept => match &seen.at_path {
            Found::Ours { token } if sealable(record, *token) => Action::Seal,
            Found::Unknown(why) => Action::Wait(why.clone()),
            _ => Action::Keep,
        },
    }
}

/// Whether a folder found with the record's (dev, ino) is surely its own, to close off: with a
/// birth time saved, that matched too; without one, only when its token is still there, so a
/// folder the user made later on a reused inode is never closed off.
fn sealable(record: &Record, token: bool) -> bool {
    record.identity.is_some_and(|i| i.birth.is_some()) || token
}

/// What's at `record`'s path and its removal name, looked at without following a link: each a
/// folder whose identity is the record's or not, and for one that is, whether its `.git` holds the
/// record's token.
pub fn observe(record: &Record) -> Seen {
    let Some(parent) = record.real.parent() else {
        let none = Found::Unknown("its path has no parent".into());
        return Seen { at_path: none.clone(), removing: none };
    };
    let dir = match open_dir(None, parent.as_os_str()) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Seen { at_path: Found::Absent, removing: Found::Absent };
        }
        Err(e) => {
            let why = Found::Unknown(format!("couldn't look in {}: {e}", untrusted(parent)));
            return Seen { at_path: why.clone(), removing: why };
        }
    };
    let name = record.real.file_name().unwrap_or_default();
    let look = |name: &OsStr| match open_dir(Some(&dir), name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Found::Absent,
        // A file or a link where the folder was: not the record's.
        Err(e)
            if e.raw_os_error() == Some(libc::ENOTDIR) || e.raw_os_error() == Some(libc::ELOOP) =>
        {
            Found::Other
        }
        Err(e) => Found::Unknown(format!("couldn't look at {}: {e}", untrusted(&record.path))),
        Ok(folder) => match (record.identity, identity(&folder)) {
            (Some(saved), Ok(now)) if same(&saved, &now) => {
                Found::Ours { token: holds_token(&folder, &record.token) }
            }
            (_, Err(e)) => {
                Found::Unknown(format!("couldn't look at {}: {e}", untrusted(&record.path)))
            }
            _ => Found::Other,
        },
    };
    Seen { at_path: look(name), removing: look(OsStr::new(&record.removing_name())) }
}

fn untrusted(p: &Path) -> String {
    crate::untrusted::path(p)
}

/// Whether `now` is the identity `saved`: the same (dev, ino), and the same birth time when one
/// was saved.
fn same(saved: &Identity, now: &Identity) -> bool {
    saved.dev == now.dev
        && saved.ino == now.ino
        && (saved.birth.is_none() || saved.birth == now.birth)
}

/// Whether the folder `folder`'s `.git` holds `token` in `TOKEN_FILE`, each opened without
/// following a link.
fn holds_token(folder: &OwnedFd, token: &str) -> bool {
    use std::io::Read;
    let Ok(git) = open_dir(Some(folder), OsStr::new(".git")) else { return false };
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    let Ok(fd) = crate::jail::open_at(Some(&git), OsStr::new(TOKEN_FILE), flags) else {
        return false;
    };
    let file = std::fs::File::from(fd);
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut text = Vec::new();
    file.take(64).read_to_end(&mut text).is_ok() && text.trim_ascii() == token.as_bytes()
}

/// The folder `name`, in `dir` or from here, opened for its path only and without following a
/// link: Err (`ENOTDIR`, `ELOOP`) for anything else at it.
pub fn open_dir(dir: Option<&OwnedFd>, name: &OsStr) -> io::Result<OwnedFd> {
    #[cfg(target_os = "linux")]
    let only_path = libc::O_PATH;
    #[cfg(not(target_os = "linux"))]
    let only_path = libc::O_RDONLY;
    crate::jail::open_at(
        dir,
        name,
        only_path | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
    )
}

/// The identity of the open folder `fd`: its (dev, ino), and its birth time where the system
/// gives one.
pub fn identity(fd: &OwnedFd) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::File::from(fd.try_clone()?);
    let m = file.metadata()?;
    Ok(Identity { dev: m.dev(), ino: m.ino(), birth: birth(fd) })
}

#[cfg(target_os = "linux")]
fn birth(fd: &OwnedFd) -> Option<(i64, u32)> {
    // SAFETY: a statx of zeros, which statx fills in.
    let mut sx: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: the path is an empty NUL-terminated string, `fd` is open, `sx` is this frame's.
    let rc = unsafe {
        libc::statx(
            fd.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            libc::STATX_BTIME,
            &raw mut sx,
        )
    };
    (rc == 0 && sx.stx_mask & libc::STATX_BTIME != 0)
        .then_some((sx.stx_btime.tv_sec, sx.stx_btime.tv_nsec))
}

#[cfg(not(target_os = "linux"))]
fn birth(_fd: &OwnedFd) -> Option<(i64, u32)> {
    None
}

/// Where the guard gets the records from (`allowed`).
enum Guard {
    /// Not yet read: the first call reads `tickets.json`.
    Unread,
    /// What the TUI handed over after its last save.
    Given(Vec<(PathBuf, PathBuf)>),
    /// As `tickets.json` was read once, or why it couldn't be.
    Read(Result<Vec<(PathBuf, PathBuf)>, String>),
    /// None: a sandbox-off session's hook, which never runs in a record's folder.
    Off,
}

#[cfg(not(test))]
static GUARD: Mutex<Guard> = Mutex::new(Guard::Unread);

/// The guard's records, read or given: the process's, or in a test, its thread's own, so one
/// test's saved state never decides another's git.
fn with_guard<T>(f: impl FnOnce(&mut Guard) -> T) -> T {
    #[cfg(not(test))]
    return f(&mut GUARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    #[cfg(test)]
    return GUARD.with(|g| f(&mut g.borrow_mut()));
}

#[cfg(test)]
thread_local! {
    static GUARD: std::cell::RefCell<Guard> = const { std::cell::RefCell::new(Guard::Unread) };
}

/// Hands the guard the records as just saved: the TUI's, after each save that worked.
pub fn hand_over(records: &[Record]) {
    let listed = records.iter().map(|r| (r.path.clone(), r.real.clone())).collect();
    with_guard(|g| *g = Guard::Given(listed));
}

/// Turns the guard off, for a sandbox-off session's hook: its session never starts at or inside a
/// record's folder, and it reads nothing it didn't before.
pub fn guard_off() {
    with_guard(|g| *g = Guard::Off);
}

/// Whether git of taskman's may run with `repo` as the project and `dir` as its folder: never at
/// or under a clone's folder (`Record::holds`), as written or resolved. The clone's `.git` is the
/// session's, so git run there on the host would run its configuration and hooks. `git::command_in`
/// asks it for every call. Outside the TUI the records are read from `tickets.json` once per
/// process; a file that can't be read refuses every call, as any folder could be one it lists.
pub fn allowed(repo: &Path, dir: &Path) -> io::Result<()> {
    with_guard(|g| {
        if matches!(*g, Guard::Unread) {
            *g = Guard::Read(read_listed(&crate::store::state_dir().join("tickets.json")));
        }
        check(g, repo, dir)
    })
}

fn check(g: &Guard, repo: &Path, dir: &Path) -> io::Result<()> {
    let listed = match g {
        Guard::Given(l) | Guard::Read(Ok(l)) => l,
        Guard::Read(Err(why)) => {
            return Err(refused(format!(
                "taskman couldn't read its saved state to tell which folders are sandboxed sessions' \
             own ({why}), so it runs no git until it can"
            )));
        }
        Guard::Off | Guard::Unread => return Ok(()),
    };
    for p in [repo, dir] {
        let real = std::fs::canonicalize(p).ok();
        let inside =
            |at: &Path| p.starts_with(at) || real.as_ref().is_some_and(|r| r.starts_with(at));
        if let Some((at, _)) = listed.iter().find(|(path, real)| inside(path) || inside(real)) {
            return Err(refused(format!(
                "git isn't run in {}: it's a sandboxed session's own clone",
                crate::untrusted::path(at)
            )));
        }
    }
    Ok(())
}

fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

/// What `allowed` needs of `tickets.json`, and nothing else.
#[derive(Deserialize)]
struct Listed {
    #[serde(default)]
    format: Option<u64>,
    #[serde(default)]
    clones: Vec<ListedRecord>,
}

#[derive(Deserialize)]
struct ListedRecord {
    path: PathBuf,
    real: PathBuf,
}

/// The records' paths, as written and resolved, in the file at `path`: none when there's no file
/// yet. Err when it can't be read or parsed, or is in a newer format than this build reads.
fn read_listed(path: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let listed: Listed = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if let Some(n) = listed.format
        && n > crate::store::FORMAT
    {
        return Err(format!("it's in format {n}, newer than this taskman reads"));
    }
    Ok(listed.clones.into_iter().map(|r| (r.path, r.real)).collect())
}

/// Clears what the guard read, for a test that sets up records of its own.
#[cfg(test)]
pub fn forget_guard() {
    with_guard(|g| *g = Guard::Unread);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(stage: Stage) -> Record {
        Record {
            id: "0123456789abcdef".into(),
            owner: Owner {
                repo: "/work/acme".into(),
                key: "ENG-52".into(),
                extra: Default::default(),
            },
            path: "/work/clones/ENG-52".into(),
            real: "/work/clones/ENG-52".into(),
            token: "fedcba9876543210".into(),
            identity: Some(Identity { dev: 1, ino: 2, birth: Some((3, 4)) }),
            branch: "eng-52".into(),
            default: "main".into(),
            start: Some("abc".into()),
            temp: None,
            stage,
            sealed: false,
            extra: Default::default(),
        }
    }

    fn seen(at_path: Found, removing: Found) -> Seen {
        Seen { at_path, removing }
    }

    /// Each stage's way out after a crash, as the plan's table has it.
    #[test]
    fn recovers_each_stage() {
        use Found::*;
        let none = seen(Absent, Absent);
        let ours = seen(Ours { token: true }, Absent);
        let other = seen(Other, Absent);
        // Reserved: run again, or dropped with no ticket.
        assert_eq!(recover(&record(Stage::Reserved), true, &none), Action::Keep);
        assert_eq!(recover(&record(Stage::Reserved), false, &none), Action::Drop);
        // Cloning: what it made is deleted and it's made again, or dropped with no ticket.
        let cloning = record(Stage::Cloning);
        assert_eq!(recover(&cloning, true, &ours), Action::Delete { then_drop: false });
        assert_eq!(recover(&cloning, false, &ours), Action::Delete { then_drop: true });
        assert_eq!(recover(&cloning, true, &none), Action::Retry { why: None });
        assert_eq!(recover(&cloning, false, &none), Action::Drop);
        assert!(matches!(recover(&cloning, true, &other), Action::Retry { why: Some(_) }));
        // A token that doesn't match isn't deleted.
        let wrong = seen(Ours { token: false }, Absent);
        assert!(matches!(recover(&cloning, true, &wrong), Action::Retry { why: Some(_) }));
        // No identity saved: only an empty folder is tidied.
        let unsaved = Record { identity: None, ..cloning.clone() };
        assert_eq!(recover(&unsaved, true, &other), Action::Tidy { then_drop: false });
        // Abandoned: deleted, then dropped.
        let abandoned = record(Stage::Abandoned);
        assert_eq!(recover(&abandoned, true, &ours), Action::Delete { then_drop: true });
        assert_eq!(recover(&abandoned, true, &none), Action::Drop);
        // Ready: stays, or closes with no ticket.
        assert_eq!(recover(&record(Stage::Ready), true, &ours), Action::Keep);
        assert_eq!(recover(&record(Stage::Ready), false, &ours), Action::Close);
        // Closing: a removal under way is finished; a folder there is kept, closed off; nothing
        // there is kept, open.
        let closing = record(Stage::Closing);
        let removing = seen(Absent, Ours { token: false });
        assert_eq!(recover(&closing, true, &removing), Action::FinishRemoving);
        assert!(matches!(recover(&closing, true, &ours), Action::Kept { seal: true, .. }));
        assert!(matches!(recover(&closing, true, &other), Action::Kept { seal: false, .. }));
        assert!(matches!(recover(&closing, true, &none), Action::Kept { seal: false, .. }));
        // Kept: closed off when it isn't, by identity.
        assert_eq!(recover(&record(Stage::Kept), true, &ours), Action::Seal);
        let sealed = Record { sealed: true, ..record(Stage::Kept) };
        assert_eq!(recover(&sealed, true, &ours), Action::Keep);
        assert_eq!(recover(&record(Stage::Kept), true, &other), Action::Keep);
    }

    /// With no birth time saved, a kept folder is closed off only when its token is still there:
    /// a folder made later on a reused inode isn't.
    #[test]
    fn seals_without_a_birth_time_only_by_token() {
        let mut kept = record(Stage::Kept);
        kept.identity = Some(Identity { dev: 1, ino: 2, birth: None });
        assert_eq!(
            recover(&kept, true, &seen(Found::Ours { token: true }, Found::Absent)),
            Action::Seal
        );
        assert_eq!(
            recover(&kept, true, &seen(Found::Ours { token: false }, Found::Absent)),
            Action::Keep
        );
        let mut closing = kept.clone();
        closing.stage = Stage::Closing;
        let found = seen(Found::Ours { token: false }, Found::Absent);
        assert!(matches!(recover(&closing, true, &found), Action::Kept { seal: false, .. }));
    }

    /// What couldn't be looked at is waited on, never acted on.
    #[test]
    fn waits_on_what_it_cant_see() {
        let dead = seen(Found::Unknown("drive gone".into()), Found::Absent);
        for stage in [Stage::Cloning, Stage::Abandoned, Stage::Closing, Stage::Kept] {
            assert!(matches!(recover(&record(stage), true, &dead), Action::Wait(_)), "{stage:?}");
        }
        let removing = seen(Found::Absent, Found::Unknown("drive gone".into()));
        assert!(matches!(recover(&record(Stage::Closing), true, &removing), Action::Wait(_)));
    }

    /// A record's folder, looked at: absent, taskman's with its token, taskman's without, a link
    /// or something else there, and a removal under way.
    #[test]
    fn observes_the_folder_by_identity_and_token() {
        let root = crate::store::state_dir().join("clone-observe");
        std::fs::create_dir_all(&root).unwrap();
        let mut r = record(Stage::Cloning);
        r.path = root.join("c");
        r.real = std::fs::canonicalize(&root).unwrap().join("c");
        assert_eq!(observe(&r), seen(Found::Absent, Found::Absent));
        std::fs::create_dir_all(r.path.join(".git")).unwrap();
        let id = identity(&open_dir(None, r.path.as_os_str()).unwrap()).unwrap();
        r.identity = Some(id);
        assert_eq!(observe(&r).at_path, Found::Ours { token: false });
        std::fs::write(r.path.join(".git").join(TOKEN_FILE), &r.token).unwrap();
        assert_eq!(observe(&r).at_path, Found::Ours { token: true });
        // A token file that's a link isn't followed.
        std::fs::remove_file(r.path.join(".git").join(TOKEN_FILE)).unwrap();
        std::fs::write(root.join("elsewhere"), &r.token).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), r.path.join(".git").join(TOKEN_FILE))
            .unwrap();
        assert_eq!(observe(&r).at_path, Found::Ours { token: false });
        // Moved aside for removal.
        std::fs::rename(&r.path, root.join(r.removing_name())).unwrap();
        assert_eq!(observe(&r), seen(Found::Absent, Found::Ours { token: false }));
        // A link at the path, to the very folder, isn't the record's.
        std::os::unix::fs::symlink(root.join(r.removing_name()), &r.path).unwrap();
        assert_eq!(observe(&r).at_path, Found::Other);
        // Another folder at the path isn't either.
        std::fs::remove_file(&r.path).unwrap();
        std::fs::create_dir(&r.path).unwrap();
        assert_eq!(observe(&r).at_path, Found::Other);
    }

    /// A clone's path must be free, apart from every project, and off the drives.
    #[test]
    fn checks_where_a_clone_goes() {
        let root = crate::store::scratch::dir().join("clone-paths");
        std::fs::create_dir_all(root.join("project/.git")).unwrap();
        std::fs::create_dir_all(root.join("clones/taken")).unwrap();
        let check = |path: &Path, records: &[Record], projects: &[PathBuf], drives: &[PathBuf]| {
            check_path_with(path, path, records, projects, drives, |_| Ok(()))
        };
        let path = root.join("clones/ENG-52");
        let project = [root.join("project")];
        assert_eq!(check(&path, &[], &project, &[]), Ok(()));
        let mut other = record(Stage::Ready);
        (other.path, other.real) = (root.join("clones"), root.join("clones"));
        assert!(check(&path, &[other.clone()], &project, &[]).unwrap_err().contains("taken"));
        // Inside one, or around one.
        (other.path, other.real) = (path.join("inner"), path.join("inner"));
        assert!(check(&path, &[other], &project, &[]).unwrap_err().contains("taken"));
        let inside = root.join("project/clone");
        assert!(check(&inside, &[], &project, &[]).unwrap_err().contains("project"));
        assert!(check(&root, &[], &project, &[]).unwrap_err().contains("project"));
        let drive = [root.join("clones")];
        assert!(check(&path, &[], &[], &drive).unwrap_err().contains("Windows"));
        let taken = root.join("clones/taken");
        assert!(check(&taken, &[], &[], &[]).unwrap_err().contains("already"));
        // The folder check is asked of the clone's parent.
        let asked = std::cell::RefCell::new(None);
        let _ = check_path_with(&path, &path, &[], &[], &[], |p| {
            *asked.borrow_mut() = Some(p.to_path_buf());
            Ok(())
        });
        assert_eq!(asked.into_inner(), Some(root.join("clones")));
        // With the real folder check, a free path under the system's folders passes it.
        let free = Path::new("/usr/taskman-no-such-clone");
        assert!(check_path(free, free, &[], &[PathBuf::from("/usr")], &[]).is_err());
        assert_eq!(check_path(free, free, &[], &[], &[]), Ok(()));
    }

    /// A folder on the way to a clone must be root's or the user's, and not writable by its group
    /// or others unless it's sticky.
    #[test]
    fn only_folders_no_one_else_can_change_are_safe() {
        let me = 1000;
        assert_eq!(unsafe_folder(true, me, 0o40755, me), None);
        assert_eq!(unsafe_folder(true, 0, 0o40755, me), None);
        assert_eq!(unsafe_folder(true, 0, 0o41777, me), None);
        assert!(unsafe_folder(true, 1001, 0o40755, me).unwrap().contains("someone else's"));
        assert!(unsafe_folder(true, me, 0o40775, me).unwrap().contains("written by others"));
        assert!(unsafe_folder(true, me, 0o40757, me).unwrap().contains("written by others"));
        assert!(unsafe_folder(false, me, 0o100644, me).unwrap().contains("isn't a folder"));
        // The system's own folders are safe, and a path through a group-writable one isn't.
        assert_eq!(safe_path(Path::new("/usr/bin")), Ok(()));
        let open = crate::store::scratch::dir().join("clone-open");
        std::fs::create_dir_all(&open).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(safe_path(&std::fs::canonicalize(&open).unwrap()).is_err());
    }

    /// A new record is Reserved, with a fresh id and token of its own, its path resolved, and
    /// refs named by its id alone.
    #[test]
    fn a_new_record_has_its_own_id_token_and_refs() {
        let dir = crate::store::scratch::dir();
        std::fs::create_dir_all(&dir).unwrap();
        let owner =
            Owner { repo: "/work/acme".into(), key: "ENG-52".into(), extra: Default::default() };
        let a = Record::reserve(owner.clone(), &dir.join("c"), "eng-52", "main").unwrap();
        let b = Record::reserve(owner, &dir.join("c"), "eng-52", "main").unwrap();
        assert_eq!(a.stage, Stage::Reserved);
        assert!(a.id != b.id && a.token != b.token && a.id.len() == 16 && a.token.len() == 16);
        assert_eq!(a.real, std::fs::canonicalize(&dir).unwrap().join("c"));
        assert_eq!(a.reference("set"), format!("{REFS}{}/set", a.id));
        assert!(a.holds(&dir.join("c/sub")) && a.holds(&a.real.join("x")) && !a.holds(&dir));
    }

    /// A path's parent must be there, and the path must name a folder.
    #[test]
    fn resolves_a_path_only_when_its_parent_is_there() {
        assert!(resolved(Path::new("relative/x")).is_err());
        assert!(resolved(Path::new("/nonexistent/x")).unwrap_err().contains("mounted"));
        assert!(resolved(Path::new("/tmp/..")).is_err());
        let dir = crate::store::scratch::dir();
        std::fs::create_dir_all(&dir).unwrap();
        let real = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(resolved(&dir.join("c")).unwrap(), real.join("c"));
    }

    /// The guard refuses git at or under a record's folder, as written or resolved, and every
    /// call when the saved state can't be read or is newer.
    #[test]
    fn the_guard_refuses_git_in_a_clone() {
        let root = crate::store::scratch::dir().join("clone-guard");
        std::fs::create_dir_all(root.join("clone/sub")).unwrap();
        std::fs::create_dir_all(root.join("project")).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(root.join("clone"), &link).unwrap();
        let mut r = record(Stage::Ready);
        (r.path, r.real) = (root.join("clone"), std::fs::canonicalize(root.join("clone")).unwrap());
        hand_over(&[r]);
        let project = root.join("project");
        assert!(allowed(&project, &project).is_ok());
        for dir in [root.join("clone"), root.join("clone/sub"), link.join("sub")] {
            let e = allowed(&project, &dir).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{}", dir.display());
        }
        // Read from the saved state: no file is none; a newer format, or one that can't be read,
        // refuses.
        let file = root.join("tickets.json");
        assert_eq!(read_listed(&file), Ok(Vec::new()));
        std::fs::write(&file, r#"{"format": 99, "clones": []}"#).unwrap();
        assert!(read_listed(&file).unwrap_err().contains("newer"));
        std::fs::write(&file, "not json").unwrap();
        assert!(read_listed(&file).is_err());
        std::fs::write(&file, r#"{"format": 2, "clones": [{"path": "/a", "real": "/b"}]}"#)
            .unwrap();
        assert_eq!(read_listed(&file).unwrap(), [(PathBuf::from("/a"), PathBuf::from("/b"))]);
        guard_off();
        assert!(allowed(&project, &root.join("clone")).is_ok());
        forget_guard();
    }
}
