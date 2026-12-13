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
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub mod folder;
pub mod make;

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

/// What tells a clone's folder from any other at the same path (`same`): its inode, and its birth
/// time where the file system gives one (`statx`), which a new folder on a reused inode doesn't
/// share. Never its device, which isn't kept across a reboot on every file system (btrfs,
/// device-mapper, NFS) and isn't needed: the folder is only ever looked for at its record's path,
/// through a parent taskman resolved. Without a birth time the inode alone could be a new
/// folder's, so nothing is deleted or closed off there unless its token is in it too
/// (`sealable`, `folder::delete`). Unknown fields are refused rather than dropped, so a new field
/// needs a new `store::TICKETS_FORMAT`, or an older build reads it as broken.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub ino: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birth: Option<(i64, u32)>,
}

/// Where a record is in its life (docs/design.md, "Sandboxed sessions' clones"). A stage an older
/// build doesn't know makes it refuse the whole state, so a new one needs a new
/// `store::TICKETS_FORMAT`.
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
        if branch == default {
            return Err(format!(
                "{branch} is the default branch; a sandboxed ticket needs a branch of its own, so \
                 change Branch in Project settings"
            ));
        }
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
/// - it's at, in or around a project's folder or its git folders (`git::project_git_folders`:
///   a `.git` file's folder and common folder too), or a ticket's worktree (`worktrees`);
/// - it's at, in or around a folder the CLIs or taskman keep their own settings in
///   (`private_folders`), which every session, sandboxed or not, would read;
/// - it's on a Windows drive (`drives`);
/// - a folder on the way to it is one someone else could change (`safe_path`).
///
/// Checked when the record is made and again before its folder is, on a worker: it resolves
/// every project's folders, any of which may be on a mount that hangs.
pub fn check_path(
    path: &Path,
    real: &Path,
    records: &[Record],
    projects: &[PathBuf],
    worktrees: &[PathBuf],
    drives: &[PathBuf],
) -> Result<(), String> {
    let near = Near { projects, worktrees, private: &private_folders() };
    check_path_with(path, real, records, &near, drives, safe_path)
}

/// The folders a clone must stay apart from, besides other clones (`check_path`).
struct Near<'a> {
    projects: &'a [PathBuf],
    worktrees: &'a [PathBuf],
    private: &'a [PathBuf],
}

/// The folders where Claude Code, Codex and taskman keep their settings, skills and state.
fn private_folders() -> Vec<PathBuf> {
    use crate::store::Cli;
    let home = crate::store::home();
    let mut folders = vec![
        home.join(".claude"),
        home.join(".codex"),
        Cli::Claude.home(),
        Cli::Codex.home(),
        crate::store::state_dir(),
    ];
    folders.extend(crate::store::config_path().parent().map(Path::to_path_buf));
    folders
}

fn check_path_with(
    path: &Path,
    real: &Path,
    records: &[Record],
    near: &Near,
    drives: &[PathBuf],
    safe: impl Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let shown = crate::untrusted::path(path);
    let apart = |folders: &[PathBuf]| !folders.iter().any(|f| overlap(f, path) || overlap(f, real));
    let with_real = |p: &Path| {
        let mut forms = vec![p.to_path_buf()];
        forms.extend(std::fs::canonicalize(p).ok());
        forms
    };
    for r in records {
        if !apart(&[r.path.clone(), r.real.clone()]) {
            return Err(format!(
                "{shown} is taken: another sandboxed ticket's clone is at {}",
                crate::untrusted::path(&r.path)
            ));
        }
    }
    for repo in near.projects {
        let mut folders = with_real(repo);
        folders.extend(with_real(&repo.join(".git")));
        // A project whose git folders can't be found could have them anywhere: no clone goes
        // anywhere until they can.
        let gits = crate::git::project_git_folders(repo).map_err(|e| {
            format!(
                "couldn't find the git folders of the project at {}, which a clone mustn't be \
                 near: {e}",
                crate::untrusted::path(repo)
            )
        })?;
        for git in gits {
            folders.extend(with_real(&git));
        }
        if !apart(&folders) {
            return Err(format!(
                "{shown} can't hold a clone: it's at, in or around the project at {}",
                crate::untrusted::path(repo)
            ));
        }
    }
    for wt in near.worktrees {
        if !apart(&with_real(wt)) {
            return Err(format!(
                "{shown} can't hold a clone: it's at, in or around the worktree at {}",
                crate::untrusted::path(wt)
            ));
        }
    }
    for own in near.private {
        if !apart(&with_real(own)) {
            return Err(format!(
                "{shown} can't hold a clone: it's at, in or around {}, whose settings every \
                 session reads",
                crate::untrusted::path(own)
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

/// Why the records read from a saved state can't be taken as they are, if so: an id or token
/// that isn't 16 lowercase hex digits (an id names refs and a folder), a path that isn't a full
/// one, or two records with one id.
pub fn check_records(records: &[Record]) -> Result<(), String> {
    let hex = |s: &str| s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    for (n, r) in records.iter().enumerate() {
        if !hex(&r.id) || !hex(&r.token) {
            return Err("a sandboxed clone's id or token in it isn't one taskman makes".into());
        }
        if ![&r.path, &r.real, &r.owner.repo].iter().all(|p| p.is_absolute()) {
            return Err("a sandboxed clone's path in it isn't a full path".into());
        }
        if records[..n].iter().any(|o| o.id == r.id) {
            return Err("two sandboxed clones in it have the same id".into());
        }
    }
    Ok(())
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

/// Where a record's folder is: at its path, or renamed for removal (`Record::removing_name`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum At {
    Path,
    Removing,
}

/// What's at a record's path, and at its removal name, as `observe` found it.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// Nothing.
    Absent,
    /// A folder whose identity is the record's; `token`: its `.git` holds the record's token;
    /// `sealed`: it's closed off already (mode 000), which keeps its `.git` from being looked in.
    Ours { token: bool, sealed: bool },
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
    /// Drop the record. Its branch and `set` ref go only under the branch's rule: both still
    /// where they were made (the step that made them undoes them so); otherwise they're kept, and
    /// the drop says so.
    Drop,
    /// Keep the record as it is, for nothing but this: what's at its path can't be told for its
    /// own, so nothing there is deleted, and the user is told why (`not_ours`).
    Leave(String),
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
    /// Close off a kept folder, at its path or its removal name, that isn't yet.
    Seal(At),
    /// Leave it, and use it for nothing this run: what's at its path couldn't be told.
    Wait(String),
}

/// What recovery does with each record, from what's saved and what's at its path: `owned`, its
/// ticket is listed and points at it; `seen`, what `observe` found. Pure, so every way through it
/// is tested. A Ready record is kept whatever is at its path: the check before each start
/// (preflight) looks at its folder's identity, so a session never starts in one that isn't the
/// record's.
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
                (Found::Ours { token: true, .. }, true) => Action::Delete { then_drop },
                // No identity saved, or its folder with no token: a deletion cut short after the
                // token went, or a session's doing. Either way only what's empty goes.
                (Found::Ours { token: false, .. }, true) | (_, false) => Action::Tidy { then_drop },
                _ if then_drop => Action::Leave(not_ours(record, false)),
                _ => Action::Retry { why: Some(not_ours(record, true)) },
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
                (_, Found::Ours { token, sealed }) => Action::Kept {
                    seal: sealable(record, *token, *sealed),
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
                    why: "its folder isn't there any more; nothing was closed off".into(),
                },
            }
        }
        Stage::Kept if record.sealed => Action::Keep,
        // Looked for at its removal name too: a removal that failed leaves it there.
        Stage::Kept => match (&seen.at_path, &seen.removing) {
            (Found::Unknown(why), _) => Action::Wait(why.clone()),
            (Found::Ours { token, sealed }, _) if sealable(record, *token, *sealed) => {
                Action::Seal(At::Path)
            }
            (_, Found::Unknown(why)) => Action::Wait(why.clone()),
            (_, Found::Ours { token, sealed }) if sealable(record, *token, *sealed) => {
                Action::Seal(At::Removing)
            }
            _ => Action::Keep,
        },
    }
}

/// Whether a folder found with the record's identity is surely its own, to close off: with a
/// birth time saved, that matched too; without one, only when its token is still there, so a
/// folder the user made later on a reused inode is never closed off. One closed off already is
/// counted too, whose token can't be read: closing it off again changes nothing.
fn sealable(record: &Record, token: bool, sealed: bool) -> bool {
    record.identity.is_some_and(|i| i.birth.is_some()) || token || sealed
}

/// What's said of a folder at `record`'s path that isn't the one taskman made there, which is
/// left as it is; `retry`: Enter makes the clone again once it's moved.
pub fn not_ours(record: &Record, retry: bool) -> String {
    let then =
        if retry { "press Enter to try again" } else { "taskman forgets it at its next start" };
    format!(
        "a folder is at {} that taskman can't tell is its own; move it, and {then}",
        crate::untrusted::path(&record.path)
    )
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
        // Maybe a drive that isn't mounted: what's on it can't be told.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let why =
                Found::Unknown(format!("{} isn't there; is its drive mounted?", untrusted(parent)));
            return Seen { at_path: why.clone(), removing: why };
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
            (Some(saved), Ok(now)) if same(&saved, &now) => Found::Ours {
                token: holds_token(&folder, &record.token),
                sealed: closed_off(&folder),
            },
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

/// Whether `now` is the identity `saved` (`Identity`): the same inode, and the same birth time
/// when one was saved.
fn same(saved: &Identity, now: &Identity) -> bool {
    saved.ino == now.ino && saved.birth.is_none_or(|birth| now.birth == Some(birth))
}

/// Whether the open folder `fd` is closed off: no permission at all.
fn closed_off(fd: &OwnedFd) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(file) = fd.try_clone().map(std::fs::File::from) else { return false };
    file.metadata().is_ok_and(|m| m.permissions().mode() & 0o7777 == 0)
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

/// The identity of the open folder `fd`: its inode, and its birth time where the system gives
/// one.
pub fn identity(fd: &OwnedFd) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::File::from(fd.try_clone()?);
    let m = file.metadata()?;
    Ok(Identity { ino: m.ino(), birth: birth(fd) })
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

/// The records' paths, as written and resolved, the guard compares with: shared, so a check runs
/// on a copy of its own while the TUI hands over the next.
type Paths = Arc<[(PathBuf, PathBuf)]>;

/// Where the guard gets the records from (`Guard::allowed`).
enum Source {
    /// Not yet read: a command of taskman's other than the TUI and its hooks, whose first call
    /// reads `tickets.json` from the state folder, none there being none.
    Unread,
    /// What the TUI handed over after its last save, or a hook read from the file its command line
    /// named; or why that couldn't be read, which refuses every call.
    Given(Result<Paths, String>),
    /// None: a sandbox-off session's hook, which never runs in a record's folder and reads
    /// nothing it didn't before.
    Off,
}

/// How long the guard waits for a path to be resolved before it refuses the call: a folder on a
/// mount that hangs can't hold up whoever asked for longer.
const RESOLVE_LIMIT: Duration = Duration::from_secs(2);

/// The same on the UI thread (`on_ui_thread`), which draws the screen: a slow drive refuses the
/// call ("try again"), while its resolve goes on, rather than freezing the screen.
const UI_RESOLVE_LIMIT: Duration = Duration::from_millis(150);

thread_local! {
    static UI_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks this thread as the TUI's: the guard waits on it for `UI_RESOLVE_LIMIT` at most.
pub fn on_ui_thread() {
    UI_THREAD.with(|u| u.set(true));
}

/// How long the guard waits for a resolve on this thread.
fn resolve_limit() -> Duration {
    if UI_THREAD.with(std::cell::Cell::get) { UI_RESOLVE_LIMIT } else { RESOLVE_LIMIT }
}

/// What the guard says when a path didn't resolve in time: a drive slow to answer, or one that
/// hangs, never a clone found.
fn not_in_time(p: &Path, then: &str) -> String {
    format!(
        "taskman couldn't check {} in time (is its drive slow to answer?), so {then}; try again",
        crate::untrusted::path(p)
    )
}

/// What resolving a path came to (`resolve`).
#[derive(Debug, PartialEq)]
pub enum Resolved {
    To(PathBuf),
    /// Nothing there to resolve: only the path as written is compared.
    Not,
    /// It didn't answer in time.
    Hung,
}

/// The guard on taskman's own git calls (`allowed`): one for the process, and one for each test's
/// thread, so one test's records never decide another's git.
pub struct Guard {
    source: Mutex<Source>,
}

impl Guard {
    pub const fn new() -> Guard {
        Guard { source: Mutex::new(Source::Unread) }
    }

    fn set(&self, source: Source) {
        *self.source.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = source;
    }

    /// The records' paths as the guard has them now, read first if they haven't been: None when
    /// it's off. The lock is held only to copy out the shared list, never while a file is read or
    /// a path resolved.
    fn paths(&self) -> Result<Option<Paths>, String> {
        let lock = || self.source.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*lock() {
            Source::Off => return Ok(None),
            Source::Given(given) => return given.clone().map(Some),
            Source::Unread => {}
        }
        let read = read_listed(&crate::store::state_dir().join("tickets.json"), true);
        let mut source = lock();
        if matches!(*source, Source::Unread) {
            *source = Source::Given(read);
        }
        match &*source {
            Source::Off | Source::Unread => Ok(None),
            Source::Given(given) => given.clone().map(Some),
        }
    }

    /// `allowed` for this guard, resolving paths with `resolve`.
    pub fn allowed_with(
        &self,
        repo: &Path,
        dir: &Path,
        resolve: impl Fn(&Path) -> Resolved,
    ) -> io::Result<()> {
        let paths = self.paths().map_err(|why| {
            refused(format!(
                "taskman couldn't read its saved state to tell which folders are sandboxed \
                 sessions' own ({why}), so it runs no git until it can"
            ))
        })?;
        let Some(paths) = paths.filter(|p| !p.is_empty()) else { return Ok(()) };
        let shown = |at: &Path| {
            refused(format!(
                "git isn't run in {}: it's a sandboxed session's own clone",
                crate::untrusted::path(at)
            ))
        };
        let asked: &[&Path] = if repo == dir { &[repo] } else { &[repo, dir] };
        // As written first, which needs no look at the disk.
        for p in asked {
            if let Some(at) = inside(&paths, p) {
                return Err(shown(at));
            }
        }
        for p in asked {
            match resolve(p) {
                Resolved::To(real) => {
                    if let Some(at) = inside(&paths, &real) {
                        return Err(shown(at));
                    }
                }
                Resolved::Not => {}
                Resolved::Hung => return Err(refused(not_in_time(p, "it ran no git there"))),
            }
        }
        Ok(())
    }

    /// Why nothing may remove `folder`, if so: it holds a record's folder or is inside one, as
    /// written or resolved.
    fn clear_of(&self, folder: &Path, resolve: impl Fn(&Path) -> Resolved) -> Result<(), String> {
        let paths = self.paths().map_err(|why| {
            format!(
                "taskman couldn't read its saved state to tell which folders are sandboxed \
                 sessions' own ({why}), so it removes nothing until it can"
            )
        })?;
        let Some(paths) = paths.filter(|p| !p.is_empty()) else { return Ok(()) };
        let near = |p: &Path| {
            paths.iter().find(|(path, real)| overlap(path, p) || overlap(real, p)).map(|(a, _)| a)
        };
        let shown = crate::untrusted::path(folder);
        let held = |at: &Path| {
            format!(
                "{shown} isn't removed: a sandboxed session's own clone is at {}",
                crate::untrusted::path(at)
            )
        };
        if let Some(at) = near(folder) {
            return Err(held(at));
        }
        match resolve(folder) {
            Resolved::To(real) => near(&real).map_or(Ok(()), |at| Err(held(at))),
            Resolved::Not => Ok(()),
            Resolved::Hung => Err(not_in_time(folder, "it removed nothing")),
        }
    }
}

/// The record whose folder holds `p`, as written or resolved, if one does.
fn inside<'a>(paths: &'a [(PathBuf, PathBuf)], p: &Path) -> Option<&'a Path> {
    paths.iter().find(|(path, real)| p.starts_with(path) || p.starts_with(real)).map(|(a, _)| &**a)
}

/// `p` resolved, by a thread of its own that's given up on after `RESOLVE_LIMIT`: a resolve on a
/// mount that hangs is left to finish, or not, on its own (`Resolver`).
pub fn resolve(p: &Path) -> Resolved {
    static RESOLVER: Resolver = Resolver::new();
    RESOLVER.resolve(p, resolve_limit(), |p| std::fs::canonicalize(p))
}

/// How many resolves may be under way at once, hung ones included.
const RESOLVING_AT_MOST: usize = 4;

/// The resolves under way: no path has two at once, and no more than `RESOLVING_AT_MOST` run, so
/// calls on a mount that hangs leave a few threads waiting on it, never one more for each call.
/// Past either, a call is refused at once (`Hung`), without a thread.
pub struct Resolver {
    pending: Mutex<Vec<PathBuf>>,
}

impl Resolver {
    pub const fn new() -> Resolver {
        Resolver { pending: Mutex::new(Vec::new()) }
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
        self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `p` resolved by `canonical` on a thread of its own, waited on for `limit`.
    fn resolve(
        &'static self,
        p: &Path,
        limit: Duration,
        canonical: impl FnOnce(&Path) -> io::Result<PathBuf> + Send + 'static,
    ) -> Resolved {
        {
            let mut pending = self.pending();
            if pending.len() >= RESOLVING_AT_MOST || pending.iter().any(|q| q == p) {
                return Resolved::Hung;
            }
            pending.push(p.to_path_buf());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let owned = p.to_path_buf();
        let started = std::thread::Builder::new().name("taskman-resolve".into()).spawn(move || {
            let real = canonical(&owned);
            self.pending().retain(|q| *q != owned);
            let _ = tx.send(real);
        });
        if started.is_err() {
            self.pending().retain(|q| q != p);
            return Resolved::Hung;
        }
        match rx.recv_timeout(limit) {
            Ok(Ok(real)) => Resolved::To(real),
            Ok(Err(_)) => Resolved::Not,
            Err(_) => Resolved::Hung,
        }
    }
}

#[cfg(not(test))]
static GUARD: Guard = Guard::new();

#[cfg(test)]
thread_local! {
    static GUARD: Guard = const { Guard::new() };
}

/// The process's guard, or in a test its thread's own.
fn with_guard<T>(f: impl FnOnce(&Guard) -> T) -> T {
    #[cfg(not(test))]
    return f(&GUARD);
    #[cfg(test)]
    return GUARD.with(f);
}

/// Hands the guard the records as just saved: the TUI's, after each save that worked.
pub fn hand_over(records: &[Record]) {
    let paths: Paths = records.iter().map(|r| (r.path.clone(), r.real.clone())).collect();
    with_guard(|g| g.set(Source::Given(Ok(paths))));
}

/// Turns the guard off, for a sandbox-off session's hook: its session never starts at or inside a
/// record's folder, and it reads nothing it didn't before.
pub fn guard_off() {
    with_guard(|g| g.set(Source::Off));
}

/// Has the guard go by the records in the state folder `state`, for a sandboxed session's hook,
/// whose command line names the folder (the TUI's own, fixed at the session's start, never one
/// the environment says): a file that isn't there, or can't be read, refuses every call.
pub fn guard_from(state: &Path) {
    let read = if state.is_absolute() {
        read_listed(&state.join("tickets.json"), false)
    } else {
        Err("the state folder it was given isn't a full path".into())
    };
    with_guard(|g| g.set(Source::Given(read)));
}

/// Whether git of taskman's may run with `repo` as the project and `dir` as its folder: never at
/// or under a clone's folder (`Record::holds`), as written or resolved. The clone's `.git` is the
/// session's, so git run there on the host would run its configuration and hooks. `git::command_in`
/// asks it for every call. With no records it does nothing more. With records, git of any
/// project, sandboxed or not, is refused in one more case: a path written outside every clone
/// that doesn't resolve in time (`RESOLVE_LIMIT`, on the UI thread `UI_RESOLVE_LIMIT`), or whose
/// resolve from an earlier call is still under way (`Resolver`): a drive slow to answer. Only `repo` and `dir` are looked
/// at, never the arguments: a fetch from a clone must go through the jail (`jail::upload_pack`),
/// never `git fetch <clone>`, which would run `git-upload-pack` on the host in the clone's
/// repository.
pub fn allowed(repo: &Path, dir: &Path) -> io::Result<()> {
    with_guard(|g| g.allowed_with(repo, dir, resolve))
}

/// Why nothing of taskman's may remove `folder` (a worktree's), if so: it holds a sandboxed
/// session's clone or is inside one, and `git worktree remove --force` would delete it whatever
/// it holds.
pub fn clear_of(folder: &Path) -> Result<(), String> {
    with_guard(|g| g.clear_of(folder, resolve))
}

fn refused(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

/// What the guard needs of `tickets.json`, and nothing else.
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
/// and `missing_ok`. Err when it can't be read or parsed, is in a newer format than this build
/// reads, is a state an earlier development build wrote (`store::old_sandbox_state`, as
/// `store::load` refuses it), or names a path that isn't a full one.
fn read_listed(path: &Path, missing_ok: bool) -> Result<Paths, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound && missing_ok => return Ok(Arc::new([])),
        Err(e) => return Err(e.to_string()),
    };
    let listed: Listed = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let ceiling = crate::store::TICKETS_FORMAT;
    if let Some(n) = listed.format
        && n > ceiling
    {
        return Err(format!("it's in format {n}, newer than this taskman reads"));
    }
    if let Some(why) = crate::store::old_sandbox_state(&bytes) {
        return Err(why);
    }
    if listed.clones.iter().any(|r| !r.path.is_absolute() || !r.real.is_absolute()) {
        return Err("a clone's path in it isn't a full path".into());
    }
    Ok(listed.clones.into_iter().map(|r| (r.path, r.real)).collect())
}

/// Clears what the guard read, for a test that sets up records of its own.
#[cfg(test)]
pub fn forget_guard() {
    with_guard(|g| g.set(Source::Unread));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn record(stage: Stage) -> Record {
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
            identity: Some(Identity { ino: 2, birth: Some((3, 4)) }),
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

    fn ours(token: bool) -> Found {
        Found::Ours { token, sealed: false }
    }

    /// Each stage's way out after a crash, as the plan's table has it.
    #[test]
    fn recovers_each_stage() {
        use Found::*;
        let none = seen(Absent, Absent);
        let theirs = seen(ours(true), Absent);
        let other = seen(Other, Absent);
        // Reserved: run again, or dropped with no ticket.
        assert_eq!(recover(&record(Stage::Reserved), true, &none), Action::Keep);
        assert_eq!(recover(&record(Stage::Reserved), false, &none), Action::Drop);
        // Cloning: what it made is deleted and it's made again, or dropped with no ticket.
        let cloning = record(Stage::Cloning);
        assert_eq!(recover(&cloning, true, &theirs), Action::Delete { then_drop: false });
        assert_eq!(recover(&cloning, false, &theirs), Action::Delete { then_drop: true });
        assert_eq!(recover(&cloning, true, &none), Action::Retry { why: None });
        assert_eq!(recover(&cloning, false, &none), Action::Drop);
        assert!(matches!(recover(&cloning, true, &other), Action::Retry { why: Some(_) }));
        // Its folder without the token (a deletion cut short after the token went) is only tidied.
        let tokenless = seen(ours(false), Absent);
        assert_eq!(recover(&cloning, true, &tokenless), Action::Tidy { then_drop: false });
        assert_eq!(recover(&cloning, false, &tokenless), Action::Tidy { then_drop: true });
        // With no ticket, a folder that can't be told for its own is left, and said, not
        // forgotten.
        let left = recover(&cloning, false, &other);
        assert!(matches!(&left, Action::Leave(why) if why.contains("can't tell")), "{left:?}");
        // No identity saved: only an empty folder is tidied.
        let unsaved = Record { identity: None, ..cloning.clone() };
        assert_eq!(recover(&unsaved, true, &other), Action::Tidy { then_drop: false });
        // Abandoned: deleted, then dropped; left when it can't be told.
        let abandoned = record(Stage::Abandoned);
        assert_eq!(recover(&abandoned, true, &theirs), Action::Delete { then_drop: true });
        assert_eq!(recover(&abandoned, true, &none), Action::Drop);
        assert!(matches!(recover(&abandoned, true, &other), Action::Leave(_)));
        // Ready: stays, or closes with no ticket.
        assert_eq!(recover(&record(Stage::Ready), true, &theirs), Action::Keep);
        assert_eq!(recover(&record(Stage::Ready), false, &theirs), Action::Close);
        // Closing: a removal under way is finished; a folder there is kept, closed off; nothing
        // there is kept, open.
        let closing = record(Stage::Closing);
        let removing = seen(Absent, ours(false));
        assert_eq!(recover(&closing, true, &removing), Action::FinishRemoving);
        assert!(matches!(recover(&closing, true, &theirs), Action::Kept { seal: true, .. }));
        assert!(matches!(recover(&closing, true, &other), Action::Kept { seal: false, .. }));
        assert!(matches!(recover(&closing, true, &none), Action::Kept { seal: false, .. }));
        // Kept: closed off when it isn't, by identity, at its path or where a removal left it.
        assert_eq!(recover(&record(Stage::Kept), true, &theirs), Action::Seal(At::Path));
        let sealed = Record { sealed: true, ..record(Stage::Kept) };
        assert_eq!(recover(&sealed, true, &theirs), Action::Keep);
        assert_eq!(recover(&record(Stage::Kept), true, &other), Action::Keep);
        let left_removing = seen(Absent, ours(false));
        assert_eq!(recover(&record(Stage::Kept), true, &left_removing), Action::Seal(At::Removing));
    }

    /// With no birth time saved, a kept folder is closed off only when its token is still there,
    /// or it's closed off already: a folder made later on a reused inode isn't.
    #[test]
    fn seals_without_a_birth_time_only_by_token() {
        let mut kept = record(Stage::Kept);
        kept.identity = Some(Identity { ino: 2, birth: None });
        assert_eq!(recover(&kept, true, &seen(ours(true), Found::Absent)), Action::Seal(At::Path));
        assert_eq!(recover(&kept, true, &seen(ours(false), Found::Absent)), Action::Keep);
        let shut = seen(Found::Ours { token: false, sealed: true }, Found::Absent);
        assert_eq!(recover(&kept, true, &shut), Action::Seal(At::Path));
        let mut closing = kept.clone();
        closing.stage = Stage::Closing;
        let found = seen(ours(false), Found::Absent);
        assert!(matches!(recover(&closing, true, &found), Action::Kept { seal: false, .. }));
        assert!(matches!(recover(&closing, true, &shut), Action::Kept { seal: true, .. }));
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

    /// Every stage, with every observation and kind of saved identity, keeps the rules nothing
    /// may break: a folder deleted only by identity and token, a removal finished only on its own
    /// folder, a folder closed off only when it's surely the record's, nothing acted on that
    /// couldn't be seen, and no record of a folder still there forgotten.
    #[test]
    fn recovery_keeps_its_rules_whatever_it_finds() {
        use Found::*;
        let unknown = Unknown("drive gone".into());
        let mut finds = vec![Absent, Other, unknown.clone()];
        for (token, sealed) in [(false, false), (false, true), (true, false), (true, true)] {
            finds.push(Ours { token, sealed });
        }
        let identities =
            [None, Some(Identity { ino: 2, birth: None }), record(Stage::Kept).identity];
        let stages = [
            Stage::Reserved,
            Stage::Cloning,
            Stage::Ready,
            Stage::Closing,
            Stage::Kept,
            Stage::Abandoned,
        ];
        let mut cases = 0;
        for stage in stages {
            for owned in [false, true] {
                for at_path in &finds {
                    for removing in &finds {
                        for identity in identities {
                            for sealed in [false, true] {
                                let r = Record { identity, sealed, ..record(stage) };
                                let a =
                                    recover(&r, owned, &seen(at_path.clone(), removing.clone()));
                                let case = format!(
                                    "{stage:?} {owned} {at_path:?} {removing:?} {identity:?} {sealed}: {a:?}"
                                );
                                let looked = matches!(
                                    stage,
                                    Stage::Cloning | Stage::Abandoned | Stage::Closing
                                ) || stage == Stage::Kept && !sealed;
                                let surely = |f: &Found| match f {
                                    Ours { token, sealed } => sealable(&r, *token, *sealed),
                                    _ => false,
                                };
                                match &a {
                                    Action::Delete { .. } => assert!(
                                        identity.is_some()
                                            && matches!(at_path, Ours { token: true, .. })
                                            && matches!(stage, Stage::Cloning | Stage::Abandoned),
                                        "{case}"
                                    ),
                                    Action::Tidy { .. } => assert!(
                                        identity.is_none()
                                            || matches!(at_path, Ours { token: false, .. }),
                                        "{case}"
                                    ),
                                    Action::FinishRemoving => assert!(
                                        stage == Stage::Closing && matches!(removing, Ours { .. }),
                                        "{case}"
                                    ),
                                    Action::Seal(At::Path) | Action::Kept { seal: true, .. } => {
                                        assert!(surely(at_path), "{case}");
                                    }
                                    Action::Seal(At::Removing) => {
                                        assert!(surely(removing), "{case}");
                                    }
                                    Action::Retry { .. } => {
                                        assert!(owned && stage == Stage::Cloning, "{case}");
                                    }
                                    Action::Drop if looked => assert!(*at_path == Absent, "{case}"),
                                    _ => {}
                                }
                                let blind = *at_path == unknown
                                    || stage == Stage::Closing && *removing == unknown;
                                if looked && blind {
                                    assert!(matches!(a, Action::Wait(_)), "{case}");
                                }
                                cases += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 6 * 2 * 7 * 7 * 3 * 2);
    }

    /// A record's folder, looked at: absent, taskman's with its token, taskman's without, a link
    /// or something else there, a removal under way, closed off, and its parent gone. Linux only,
    /// as sandboxed sessions are: elsewhere a folder can't be opened for its path alone.
    #[cfg(target_os = "linux")]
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
        assert_eq!(observe(&r).at_path, ours(false));
        std::fs::write(r.path.join(".git").join(TOKEN_FILE), &r.token).unwrap();
        assert_eq!(observe(&r).at_path, ours(true));
        // Closed off: its token can't be read, but it's the record's.
        use std::os::unix::fs::PermissionsExt;
        let mode = |m| std::fs::set_permissions(&r.path, std::fs::Permissions::from_mode(m));
        mode(0o000).unwrap();
        let shut = observe(&r).at_path;
        mode(0o755).unwrap();
        assert!(matches!(shut, Found::Ours { sealed: true, .. }), "{shut:?}");
        // A token file that's a link isn't followed.
        std::fs::remove_file(r.path.join(".git").join(TOKEN_FILE)).unwrap();
        std::fs::write(root.join("elsewhere"), &r.token).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), r.path.join(".git").join(TOKEN_FILE))
            .unwrap();
        assert_eq!(observe(&r).at_path, ours(false));
        // Moved aside for removal.
        std::fs::rename(&r.path, root.join(r.removing_name())).unwrap();
        assert_eq!(observe(&r), seen(Found::Absent, ours(false)));
        // A link at the path, to the very folder, isn't the record's.
        std::os::unix::fs::symlink(root.join(r.removing_name()), &r.path).unwrap();
        assert_eq!(observe(&r).at_path, Found::Other);
        // Another folder at the path isn't either.
        std::fs::remove_file(&r.path).unwrap();
        std::fs::create_dir(&r.path).unwrap();
        assert_eq!(observe(&r).at_path, Found::Other);
        // Its parent gone, as a drive that isn't mounted: nothing can be told.
        r.real = root.join("unmounted/c");
        assert!(matches!(observe(&r).at_path, Found::Unknown(why) if why.contains("mounted")));
    }

    /// A folder's identity is its inode and birth time, never its device, which can change
    /// across a reboot (NFS); without a birth time, its inode, and what acts on it also needs the
    /// token (`sealable`).
    #[test]
    fn an_identity_needs_no_device() {
        let saved = Identity { ino: 2, birth: Some((3, 4)) };
        assert!(same(&saved, &saved));
        assert!(!same(&saved, &Identity { ino: 5, ..saved }));
        assert!(!same(&saved, &Identity { birth: Some((3, 5)), ..saved }));
        assert!(!same(&saved, &Identity { birth: None, ..saved }));
        let bare = Identity { birth: None, ..saved };
        assert!(same(&bare, &Identity { birth: Some((7, 8)), ..bare }));
        assert!(!same(&bare, &Identity { ino: 5, ..bare }));
        // On NFS after a reboot: the device changed, the inode didn't; the identity is the
        // record's, and the token decides.
        let mut kept = record(Stage::Kept);
        kept.identity = Some(bare);
        assert!(!sealable(&kept, false, false));
        assert!(sealable(&kept, true, false));
    }

    /// A record reads back with every field it had and any it didn't know; an identity with a
    /// field this build doesn't know is refused, not read short.
    #[test]
    fn a_record_reads_back_whole() {
        let mut r = record(Stage::Kept);
        r.temp = Some("tmp-1".into());
        r.sealed = true;
        let mut value = serde_json::to_value(&r).unwrap();
        value["later"] = serde_json::json!({"a": 1});
        value["owner"]["also"] = serde_json::json!(true);
        let back: Record = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), value);
        assert_eq!(Record { extra: Default::default(), ..back.clone() }.identity, r.identity);
        value["identity"]["fsid"] = serde_json::json!(1);
        assert!(serde_json::from_value::<Record>(value).is_err());
    }

    /// Records read from a saved state are checked: ids and tokens as taskman makes them, full
    /// paths and one record to an id.
    #[test]
    fn checks_records_as_read() {
        let good = record(Stage::Ready);
        assert_eq!(check_records(std::slice::from_ref(&good)), Ok(()));
        for bad in [
            Record { id: "../../etc".into(), ..good.clone() },
            Record { id: "0123456789ABCDEF".into(), ..good.clone() },
            Record { token: "short".into(), ..good.clone() },
            Record { path: "relative/c".into(), ..good.clone() },
            Record { real: "relative/c".into(), ..good.clone() },
        ] {
            assert!(check_records(std::slice::from_ref(&bad)).is_err(), "{bad:?}");
        }
        assert!(check_records(&[good.clone(), good]).unwrap_err().contains("same id"));
    }

    /// A clone's path must be free, apart from every project, its git folders wherever they
    /// are, every ticket's worktree and the CLIs' and taskman's own folders, and off the drives.
    #[test]
    fn checks_where_a_clone_goes() {
        let root = crate::store::scratch::dir().join("clone-paths");
        std::fs::create_dir_all(root.join("project/.git")).unwrap();
        std::fs::create_dir_all(root.join("clones/taken")).unwrap();
        let project = [root.join("project")];
        let check = |path: &Path, records: &[Record], projects: &[PathBuf], drives: &[PathBuf]| {
            let near = Near { projects, worktrees: &[], private: &[] };
            check_path_with(path, path, records, &near, drives, |_| Ok(()))
        };
        let path = root.join("clones/ENG-52");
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
        // A project whose .git is a file: its git folder, elsewhere, is the project's too.
        let git_dir = root.join("elsewhere/acme.git");
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        let made = std::process::Command::new("git")
            .args(["init", "-q", "--separate-git-dir"])
            .arg(&git_dir)
            .arg(root.join("separate"))
            .status()
            .unwrap();
        assert!(made.success());
        let separate = [root.join("separate")];
        let in_git = git_dir.join("clone");
        assert!(check(&in_git, &[], &separate, &[]).unwrap_err().contains("project"));
        assert_eq!(check(&path, &[], &separate, &[]), Ok(()));
        // One whose git folders can't be found refuses every path, wherever they'd be.
        let gone = [root.join("gone")];
        let why = check(&path, &[], &gone, &[]).unwrap_err();
        assert!(why.contains("couldn't find the git folders"), "{why}");
        // A ticket's worktree, and the folders every session reads its settings from.
        let wt = [root.join("worktrees/ENG-1")];
        let near = Near { projects: &[], worktrees: &wt, private: &[] };
        let in_wt = root.join("worktrees/ENG-1/clone");
        let e = check_path_with(&in_wt, &in_wt, &[], &near, &[], |_| Ok(())).unwrap_err();
        assert!(e.contains("worktree"), "{e}");
        let own = [root.join("home/.claude")];
        let near = Near { projects: &[], worktrees: &[], private: &own };
        let skills = root.join("home/.claude/skills");
        let e = check_path_with(&skills, &skills, &[], &near, &[], |_| Ok(())).unwrap_err();
        assert!(e.contains("settings"), "{e}");
        assert!(private_folders().contains(&crate::store::home().join(".claude")));
        assert!(private_folders().contains(&crate::store::state_dir()));
        // The folder check is asked of the clone's parent.
        let asked = std::cell::RefCell::new(None);
        let near = Near { projects: &[], worktrees: &[], private: &[] };
        let _ = check_path_with(&path, &path, &[], &near, &[], |p| {
            *asked.borrow_mut() = Some(p.to_path_buf());
            Ok(())
        });
        assert_eq!(asked.into_inner(), Some(root.join("clones")));
        // With the real folder check, a free path under the system's folders passes it.
        let free = Path::new("/usr/taskman-no-such-clone");
        assert!(check_path(free, free, &[], &[PathBuf::from("/usr")], &[], &[]).is_err());
        assert_eq!(check_path(free, free, &[], &[], &[], &[]), Ok(()));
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
        // The system's own folders are safe, and a path through a group-writable one isn't: the
        // one made here, not one on the way to it, which a temporary folder's can be.
        assert_eq!(safe_path(Path::new("/usr/bin")), Ok(()));
        let scratch = crate::store::scratch::dir();
        std::fs::create_dir_all(&scratch).unwrap();
        let scratch = std::fs::canonicalize(&scratch).unwrap();
        use std::os::unix::fs::PermissionsExt;
        // The test's own folder, made as the umask says.
        std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o755)).unwrap();
        if let Err(e) = safe_path(&scratch) {
            assert!(std::env::var_os("CI").is_none(), "{e}");
            eprintln!("skipped: the scratch folder's own path isn't one a clone could go in: {e}");
            return;
        }
        let open = scratch.join("clone-open");
        std::fs::create_dir_all(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let e = safe_path(&open).unwrap_err();
        assert!(e.contains("clone-open") && e.contains("written by others"), "{e}");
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
        let b = Record::reserve(owner.clone(), &dir.join("c"), "eng-52", "main").unwrap();
        let default = Record::reserve(owner, &dir.join("c"), "main", "main").unwrap_err();
        assert!(default.contains("the default branch"), "{default}");
        assert_eq!(a.stage, Stage::Reserved);
        assert!(a.id != b.id && a.token != b.token && a.id.len() == 16 && a.token.len() == 16);
        assert_eq!(check_records(&[a.clone(), b]), Ok(()));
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

    fn given(paths: &[(&str, &str)]) -> Guard {
        let g = Guard::new();
        let paths: Paths =
            paths.iter().map(|(a, b)| (PathBuf::from(a), PathBuf::from(b))).collect();
        g.set(Source::Given(Ok(paths)));
        g
    }

    /// With no records, or off, the guard looks at nothing: no path is resolved.
    #[test]
    fn the_guard_does_nothing_without_records() {
        let calls = std::cell::Cell::new(0);
        let count = |_: &Path| {
            calls.set(calls.get() + 1);
            Resolved::Not
        };
        let p = Path::new("/work/acme");
        given(&[]).allowed_with(p, p, count).unwrap();
        let off = Guard::new();
        off.set(Source::Off);
        off.allowed_with(p, p, count).unwrap();
        assert_eq!(calls.get(), 0);
        // With one, a path that is the clone as written needs no resolve either.
        let one = given(&[("/c/clone", "/real/clone")]);
        assert!(one.allowed_with(Path::new("/c/clone/x"), p, count).is_err());
        assert_eq!(calls.get(), 0);
        assert!(one.allowed_with(p, p, count).is_ok());
        assert_eq!(calls.get(), 1);
    }

    /// A check resolving a path that hangs holds up no other: not another thread's check, nor
    /// the TUI handing over its records. One that hangs past its limit is refused.
    #[test]
    fn a_hung_resolve_holds_up_no_other_check() {
        use std::sync::mpsc::channel;
        let g = Arc::new(given(&[("/c/clone", "/real/clone")]));
        let (entered, inside) = channel();
        let (release, released) = channel::<()>();
        let slow = {
            let g = g.clone();
            std::thread::spawn(move || {
                let p = Path::new("/w/link");
                g.allowed_with(p, p, |_| {
                    entered.send(()).unwrap();
                    released.recv().unwrap();
                    Resolved::To("/real/clone/sub".into())
                })
            })
        };
        inside.recv().unwrap();
        let (done, answered) = channel();
        let quick = {
            let g = g.clone();
            std::thread::spawn(move || {
                let p = Path::new("/w/other");
                let free = g.allowed_with(p, p, |_| Resolved::Not).is_ok();
                let clone = Path::new("/c/clone");
                let held = g.allowed_with(clone, clone, |_| Resolved::Not).is_err();
                g.set(Source::Given(Ok(Arc::new([(
                    PathBuf::from("/c/clone"),
                    PathBuf::from("/real/clone"),
                )]))));
                done.send((free, held)).unwrap();
            })
        };
        let answer = answered.recv_timeout(Duration::from_secs(10));
        release.send(()).unwrap();
        assert_eq!(answer, Ok((true, true)), "a check waited on another's resolve");
        quick.join().unwrap();
        // The slow one, resolved into the clone, is refused.
        assert!(slow.join().unwrap().is_err());
        let p = Path::new("/w/far");
        let e = g.allowed_with(p, p, |_| Resolved::Hung).unwrap_err();
        assert!(e.to_string().contains("couldn't check /w/far in time"), "{e}");
        assert!(e.to_string().ends_with("try again"), "{e}");
        let e = g.clear_of(p, |_| Resolved::Hung).unwrap_err();
        assert!(e.contains("removed nothing; try again"), "{e}");
    }

    /// The UI thread waits on a resolve for a moment only; other threads, a while.
    #[test]
    fn the_ui_thread_waits_on_a_resolve_for_a_moment() {
        assert_eq!(resolve_limit(), RESOLVE_LIMIT);
        let ui = std::thread::spawn(|| {
            on_ui_thread();
            resolve_limit()
        });
        assert_eq!(ui.join().unwrap(), UI_RESOLVE_LIMIT);
        assert!(UI_RESOLVE_LIMIT <= Duration::from_millis(200));
    }

    /// A resolve gives the real path, nothing for a path that isn't there, and is given up on
    /// when it doesn't answer.
    #[test]
    fn resolves_by_a_thread_of_its_own() {
        let root = crate::store::scratch::dir().join("clone-resolve");
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        let real = std::fs::canonicalize(root.join("real")).unwrap();
        assert_eq!(resolve(&root.join("link")), Resolved::To(real));
        assert_eq!(resolve(&root.join("nothing")), Resolved::Not);
    }

    /// Resolves that hang leave at most one thread for each path and a few in all: a call past
    /// either is refused at once without starting another. Once they end, resolving goes on.
    #[test]
    fn hung_resolves_dont_pile_up() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static RESOLVER: Resolver = Resolver::new();
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = Arc::new(Mutex::new(held));
        let hang = || {
            let held = held.clone();
            move |p: &Path| {
                STARTED.fetch_add(1, Ordering::SeqCst);
                let _ = held.lock().unwrap().recv();
                Ok(p.to_path_buf())
            }
        };
        let short = Duration::from_millis(20);
        let at = |n: usize| PathBuf::from(format!("/hung/{n}"));
        assert_eq!(RESOLVER.resolve(&at(0), short, hang()), Resolved::Hung);
        // The same path again starts nothing.
        assert_eq!(RESOLVER.resolve(&at(0), short, hang()), Resolved::Hung);
        assert_eq!(STARTED.load(Ordering::SeqCst), 1);
        for n in 1..RESOLVING_AT_MOST {
            assert_eq!(RESOLVER.resolve(&at(n), short, hang()), Resolved::Hung);
        }
        let started = || {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while STARTED.load(Ordering::SeqCst) < RESOLVING_AT_MOST
                && std::time::Instant::now() < deadline
            {
                std::thread::yield_now();
            }
            STARTED.load(Ordering::SeqCst)
        };
        assert_eq!(started(), RESOLVING_AT_MOST);
        // Past the limit, nothing starts, whatever the path.
        let free = Path::new("/free");
        assert_eq!(RESOLVER.resolve(free, short, |p| Ok(p.to_path_buf())), Resolved::Hung);
        assert_eq!(STARTED.load(Ordering::SeqCst), RESOLVING_AT_MOST);
        for _ in 0..RESOLVING_AT_MOST {
            release.send(()).unwrap();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !RESOLVER.pending().is_empty() && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        let long = Duration::from_secs(10);
        assert_eq!(
            RESOLVER.resolve(free, long, |p| Ok(p.to_path_buf())),
            Resolved::To(free.into())
        );
    }

    /// Records handed to a guard refuse git there from any thread: the guard is one value,
    /// shared, as the process's is in the TUI.
    #[test]
    fn a_guards_records_hold_on_every_thread() {
        let root = crate::store::scratch::dir().join("clone-threads");
        std::fs::create_dir_all(root.join("clone/sub")).unwrap();
        let real = std::fs::canonicalize(root.join("clone")).unwrap();
        let g = Arc::new(Guard::new());
        g.set(Source::Given(Ok(Arc::new([(root.join("clone"), real)]))));
        let worker = {
            let (g, dir) = (g.clone(), root.join("clone/sub"));
            std::thread::spawn(move || g.allowed_with(&dir, &dir, resolve))
        };
        let e = worker.join().unwrap().unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    }

    /// The guard refuses git at or under a record's folder, as written or resolved, through
    /// `git::run` itself, and every call when the saved state can't be read, is newer, or is one
    /// an earlier development build wrote.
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
        // Through git::run, on a repository git would otherwise run in.
        let made = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(root.join("clone"))
            .status()
            .unwrap();
        assert!(made.success());
        let e = crate::git::run(&link, &["status"], Duration::from_secs(10)).unwrap_err();
        assert!(crate::git::refused(&e) && e.to_string().contains("own clone"), "{e}");
        // Read from the saved state: no file is none for a command, but refuses a sandboxed
        // hook's; a newer format, one that can't be read, or an old development state refuses.
        let file = root.join("tickets.json");
        assert_eq!(read_listed(&file, true).unwrap().len(), 0);
        assert!(read_listed(&file, false).is_err());
        std::fs::write(&file, r#"{"format": 99, "clones": []}"#).unwrap();
        assert!(read_listed(&file, true).unwrap_err().contains("newer"));
        std::fs::write(&file, "not json").unwrap();
        assert!(read_listed(&file, true).is_err());
        std::fs::write(&file, r#"{"format": 2, "clones": [{"path": "a", "real": "/b"}]}"#).unwrap();
        assert!(read_listed(&file, true).unwrap_err().contains("full path"));
        std::fs::write(&file, r#"{"format": 2, "clones": [{"path": "/a", "real": "/b"}]}"#)
            .unwrap();
        assert_eq!(
            &*read_listed(&file, true).unwrap(),
            [(PathBuf::from("/a"), PathBuf::from("/b"))]
        );
        std::fs::write(&file, crate::store::tests::OLD_DEV_STATE).unwrap();
        assert!(read_listed(&file, true).unwrap_err().contains("development build"));
        // A sandboxed hook's guard goes by the folder it's given, and refuses without a file.
        guard_from(&root.join("nowhere"));
        assert!(allowed(&project, &project).is_err());
        guard_from(Path::new("relative"));
        assert!(allowed(&project, &project).is_err());
        guard_off();
        assert!(allowed(&project, &root.join("clone")).is_ok());
        forget_guard();
    }

    /// Nothing removes a folder that holds a clone or is inside one, as written or resolved.
    #[test]
    fn no_removal_takes_a_clone_with_it() {
        let g = given(&[("/w/clones/c", "/real/clones/c")]);
        assert!(
            g.clear_of(Path::new("/w/clones"), |_| Resolved::Not)
                .unwrap_err()
                .contains("/w/clones/c")
        );
        assert!(g.clear_of(Path::new("/w/clones/c/sub"), |_| Resolved::Not).is_err());
        assert_eq!(g.clear_of(Path::new("/w/wt"), |_| Resolved::Not), Ok(()));
        let into = |_: &Path| Resolved::To("/real".into());
        assert!(g.clear_of(Path::new("/w/wt"), into).is_err());
        assert!(g.clear_of(Path::new("/w/wt"), |_| Resolved::Hung).is_err());
        assert_eq!(given(&[]).clear_of(Path::new("/w/clones"), |_| Resolved::Hung), Ok(()));
    }
}
