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
#[cfg(target_os = "linux")]
use std::ffi::OsStr;
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

// Linux only, as sandboxed sessions are: elsewhere a folder can't be opened for its path alone.
#[cfg(target_os = "linux")]
pub mod fetch;
#[cfg(target_os = "linux")]
pub mod folder;
#[cfg(target_os = "linux")]
pub mod import;
#[cfg(target_os = "linux")]
pub mod make;
#[cfg(target_os = "linux")]
pub mod refs;

/// The file in a clone's `.git` that holds its record's token: made by taskman right after the
/// folder, before anything is cloned into it.
#[cfg(target_os = "linux")]
pub const TOKEN_FILE: &str = "taskman-token";

/// Where a clone's refs live in the user's repository: `refs/taskman/<id>/import` and
/// `refs/taskman/<id>/set`, and for a branch it took over from the ticket's worktree,
/// `refs/taskman/<id>/before`.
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
    pub stage: Stage,
    /// For a kept clone: whether its folder has been closed off (mode 000).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sealed: bool,
    /// Its branch was the ticket's own before the clone, one taskman made for it
    /// (`Ticket::made_branch`): the record takes it over (its `set` ref at the tip it found, so
    /// its imports move it), and never deletes it (`make::undo_branch`), as its `start` is the
    /// branch itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adopted: bool,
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

/// What tells a clone's folder from any other at the same path (`same`): its inode, its birth time
/// where the file system gives one (`statx`), which a new folder on a reused inode doesn't share,
/// and its device as seen in the boot it was made in, so nothing else is taken for it: a folder
/// with the same inode on another device (a mount put over the path) isn't the record's. A device
/// isn't kept across a reboot on every file system (btrfs, device-mapper, NFS), so after one it
/// isn't compared, as for a record saved without it: the folder is only ever looked for at its
/// record's path, through a parent taskman resolved. Without a birth time the inode alone could be
/// a new folder's, so nothing is deleted or closed off there unless its token is in it too
/// (`sealable`, `folder::delete`). Unknown fields are refused rather than dropped, so a new field
/// needs a new `store::TICKETS_FORMAT`, or an older build reads it as broken. `device` came without
/// one, as only development builds had records then.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub ino: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub birth: Option<(i64, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<Device>,
}

/// A folder's device (`st_dev`), and the boot it was seen in (the kernel's `boot_id`, as two
/// halves), within which the number stands for the same file system.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub dev: u64,
    pub boot: [u64; 2],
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
    /// Its ticket closed: once its session has stopped, its work is fetched a last time, and it's
    /// Kept. A restart goes on with it.
    Closing,
    /// Its folder is kept, closed off, for the user to look at or delete: nothing removes it.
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
            stage: Stage::Reserved,
            sealed: false,
            adopted: false,
            extra: crate::store::Extra::new(),
        })
    }

    /// The record's ref `name` in the user's repository (`REFS`).
    pub fn reference(&self, name: &str) -> String {
        format!("{REFS}{}/{name}", self.id)
    }

    /// The name the folder is renamed to while it's being removed.
    #[cfg(target_os = "linux")]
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

/// The sandboxed clone `folder` is in, if any: the record whose folder it is or is inside, as
/// written or resolved on either side, so no ordinary session or worktree goes there. The one place
/// that decides whether a folder is a clone's, for everything that would put an ordinary session or
/// a worktree there: adding a ticket, a PR lookup's worktree, an ordinary start in the TUI or
/// through `taskman resume`. Err when where `folder` leads can't be told, other than its not being
/// there, which callers refuse on: it could be a clone's. A record's own folder of taskman's
/// (`own_folder`: its home, outbox and caches, which its session writes too) counts as its clone.
/// With no records, nothing on the drive is looked at.
pub fn owner_of<'a>(folder: &Path, records: &'a [Record]) -> Result<Option<&'a Record>, String> {
    if records.is_empty() {
        return Ok(None);
    }
    let written = std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf());
    let resolved = match std::fs::canonicalize(&written) {
        Ok(real) => Some(real),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(format!(
                "couldn't tell whether {} is a sandboxed ticket's clone: {e}",
                crate::untrusted::path(folder)
            ));
        }
    };
    let forms = std::iter::once(&written).chain(&resolved);
    // The state folder as written and resolved, as a folder in it is either.
    let state = crate::store::state_dir();
    let states: Vec<PathBuf> =
        std::iter::once(state.clone()).chain(std::fs::canonicalize(&state).ok()).collect();
    let found = |r: &&Record| {
        let own = states.iter().map(|s| own_folder(s, &r.id));
        let mut theirs = [r.path.clone(), r.real.clone()].into_iter().chain(own);
        theirs.any(|t| forms.clone().any(|f| f.starts_with(&t)))
    };
    Ok(records.iter().find(found))
}

/// What's said of an ordinary session or worktree that would be at `folder`, the clone of
/// `record`'s ticket.
pub fn a_clones(folder: &Path, record: &Record) -> String {
    format!(
        "{} is {}'s sandboxed clone, where only its sandboxed session runs",
        crate::untrusted::path(folder),
        crate::untrusted::line(&record.owner.key)
    )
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

/// What a project at `repo` means for sandboxed tickets when it's the user's home folder, or a
/// folder around it, for the user to read: None when it's neither. Every project under home has
/// its clones there too, beside it, and none goes in a project's folder (`check_path`).
pub fn around_home(repo: &Path) -> Option<String> {
    let home = crate::store::home();
    let real = std::fs::canonicalize(&home).unwrap_or_else(|_| home.clone());
    let what = if repo == home || repo == real {
        "~ is your whole home folder".to_string()
    } else if home.starts_with(repo) || real.starts_with(repo) {
        format!("{} holds your whole home folder", crate::untrusted::path(repo))
    } else {
        return None;
    };
    Some(format!(
        "{what}, so while it's a project, no project inside it has a place for a sandboxed \
         ticket's copy"
    ))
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
        // Said apart from the rest, with what to do: nothing on screen tells that a project
        // elsewhere keeps this ticket's clone from being made.
        if folders.iter().any(|f| path.starts_with(f) || real.starts_with(f)) {
            let why = around_home(repo).unwrap_or_else(|| {
                format!("it's at or inside the project at {}", crate::untrusted::path(repo))
            });
            return Err(format!(
                "{shown} can't hold a clone: {why}. Delete that project in Settings to use \
                 sandboxed tickets here, or start this one as a normal session"
            ));
        }
        folders.extend(with_real(&repo.join(".git")));
        // A project whose git folders can't be found could have them anywhere: no clone goes
        // anywhere until they can. A folder seen to hold no git at all (an agent's folder-only
        // project) has none: only the folder itself is kept apart.
        let gits = match crate::git::project_git_folders(repo) {
            Ok(gits) => gits,
            Err(_) if crate::git::plain_folder(repo) => Vec::new(),
            Err(e) => {
                return Err(format!(
                    "couldn't find the git folders of the project at {}, which a clone mustn't \
                     be near: {e}",
                    crate::untrusted::path(repo)
                ));
            }
        };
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

/// Whether `s` is an id or token as taskman makes them: 16 lowercase hex digits. An id names refs
/// and folders, so nothing else is taken for one.
pub fn is_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// tickets.json's clone records: those taskman acts on (`ok`, which the type derefs to), and those
/// it can't take as they are (`held`). One record that can't be used affects only its own ticket:
/// the rest of the state, ordinary projects and other clones included, is read as usual.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Records {
    pub ok: Vec<Record>,
    pub held: Vec<Held>,
}

/// A record taskman can't take as it is: an id or token it doesn't make, an owner that isn't a full
/// path, a field it can't read, or an id another record has too (then neither is used). It's kept
/// as it was written and written back unchanged, never dropped. Its folder is still kept from
/// ordinary sessions, worktrees and other clones (`guard`), and nothing that needs its identity is
/// done with it: its ticket's clone isn't started, fetched, looked at or closed until the file is
/// fixed.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub raw: serde_json::Value,
    /// Why it can't be used, said to the user.
    pub why: String,
    /// What it holds that keeps other sessions out of its folder: its paths, owner and branch as
    /// written, and its id only if it's one taskman makes (`is_id`), as an id names folders. Never
    /// acted on as a record.
    pub guard: Record,
}

impl Held {
    fn new(raw: serde_json::Value, why: String) -> Held {
        let text =
            |v: &serde_json::Value, k: &str| v.get(k).and_then(|v| v.as_str()).map(String::from);
        let owner = raw.get("owner").cloned().unwrap_or_default();
        let guard = Record {
            id: text(&raw, "id").filter(|id| is_id(id)).unwrap_or_default(),
            owner: Owner {
                repo: text(&owner, "repo").unwrap_or_default().into(),
                key: text(&owner, "key").unwrap_or_default(),
                extra: Default::default(),
            },
            path: text(&raw, "path").unwrap_or_default().into(),
            real: text(&raw, "real").unwrap_or_default().into(),
            token: String::new(),
            identity: None,
            branch: text(&raw, "branch").unwrap_or_default(),
            default: String::new(),
            start: None,
            stage: Stage::Kept,
            sealed: false,
            adopted: false,
            extra: Default::default(),
        };
        Held { raw, why, guard }
    }

    /// Its id as written, whatever it is: what its ticket's `clone_id` names.
    pub fn id(&self) -> Option<&str> {
        self.raw.get("id")?.as_str()
    }
}

impl Records {
    /// Sorts records as read: each that's one taskman makes is used, and any other held.
    fn sort(values: Vec<serde_json::Value>) -> Records {
        let mut ok = Vec::new();
        let mut held = Vec::new();
        for v in values {
            match serde_json::from_value::<Record>(v.clone()) {
                Ok(r) if !is_id(&r.id) || !is_id(&r.token) => {
                    held.push(Held::new(v, "its id or token isn't one taskman makes".into()));
                }
                Ok(r) if !r.owner.repo.is_absolute() => {
                    held.push(Held::new(v, "its project's folder isn't a full path".into()));
                }
                Ok(r) => ok.push((r, v)),
                Err(e) => held.push(Held::new(v, format!("it can't be read: {e}"))),
            }
        }
        let twice = |id: &str| ok.iter().filter(|(r, _): &&(Record, _)| r.id == id).count() > 1;
        let (twins, ok): (Vec<_>, Vec<_>) = ok.iter().cloned().partition(|(r, _)| twice(&r.id));
        held.extend(twins.into_iter().map(|(_, v)| Held::new(v, "another has its id".into())));
        Records { ok: ok.into_iter().map(|(r, _)| r).collect(), held }
    }

    /// Every record's guard: the records used and the held ones' `Held::guard`, for whatever keeps
    /// other sessions, worktrees and clones out of a clone's folder.
    pub fn guards(&self) -> Vec<Record> {
        guards(&self.ok, &self.held)
    }

    pub fn is_empty(&self) -> bool {
        self.ok.is_empty() && self.held.is_empty()
    }

    /// Why the state can't be read, if so: a record whose folder isn't a full path, used or held,
    /// as then which folders to keep other sessions out of can't be told.
    pub fn check(&self) -> Result<(), String> {
        if self.guards().iter().any(|r| !r.path.is_absolute() || !r.real.is_absolute()) {
            return Err("a sandboxed clone's path in it isn't a full path".into());
        }
        Ok(())
    }

    /// The held record ticket `id` points to, if so.
    pub fn held(&self, id: &str) -> Option<&Held> {
        held(&self.held, id)
    }
}

/// `ok` and the guards of `held` (`Records::guards`).
pub fn guards(ok: &[Record], held: &[Held]) -> Vec<Record> {
    ok.iter().cloned().chain(held.iter().map(|h| h.guard.clone())).collect()
}

/// The record of `held` that a ticket's `clone_id` of `id` points to.
pub fn held<'a>(held: &'a [Held], id: &str) -> Option<&'a Held> {
    held.iter().find(|h| h.id() == Some(id))
}

impl std::ops::Deref for Records {
    type Target = Vec<Record>;
    fn deref(&self) -> &Vec<Record> {
        &self.ok
    }
}

impl std::ops::DerefMut for Records {
    fn deref_mut(&mut self) -> &mut Vec<Record> {
        &mut self.ok
    }
}

impl Serialize for Records {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(Some(self.ok.len() + self.held.len()))?;
        for r in &self.ok {
            seq.serialize_element(r)?;
        }
        for h in &self.held {
            seq.serialize_element(&h.raw)?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for Records {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Records, D::Error> {
        Ok(Records::sort(Vec::<serde_json::Value>::deserialize(d)?))
    }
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
    /// The device of the folder at the path, as seen in this boot, when it's the record's: saved
    /// in the record once its token matched in a boot other than its device's (`renewed`).
    pub device: Option<Device>,
    /// Why a folder absent at its path may still be there, on a drive that isn't mounted, its
    /// mount point left empty: its project's repository is gone too, or the folder it was in is
    /// on another device than the record's, as seen in this boot. None when its absence can be
    /// taken as deleted, and when it isn't absent.
    pub unmounted: Option<String>,
}

/// `record`'s identity with its device as `seen` in this boot, when that's new and the folder at
/// its path is the record's by its token too: after a reboot (or for a record saved without one),
/// so the device is compared again within this boot, as a mount over the path would differ. None
/// when nothing changes.
pub fn renewed(record: &Record, seen: &Seen) -> Option<Identity> {
    let (saved, now) = (record.identity?, seen.device?);
    let ours = matches!(seen.at_path, Found::Ours { token: true, .. });
    (ours && saved.device.is_none_or(|d| d.boot != now.boot))
        .then_some(Identity { device: Some(now), ..saved })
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
    /// Take the folder away if it holds only what taskman put there first, on its token
    /// (`folder::clear`), then retry or drop; anything more in it, or no token, and it's kept and
    /// the user told.
    Clear { then_drop: bool },
    /// Take away `.taskman-removing-<id>`, which only an earlier build made, as `Clear` would,
    /// then drop the record.
    FinishRemoving,
    /// To Closing: its ticket is gone.
    Close,
    /// To Kept; `seal` when its folder is there and is the record's.
    Kept { seal: bool, why: String },
    /// Close off a kept folder, at its path or its removal name, that isn't yet.
    Seal(At),
    /// Forget a kept record whose folder is gone, the user's to delete: nothing is left of it to
    /// lose. Its branch and refs stay as they are.
    Forget,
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
                // Its token there, or no identity saved (what's there may be what taskman made
                // before it could save one, or anyone's): `folder::clear` takes it away only on
                // its token and only while nothing else is in it. A folder a session had, its
                // Ready lost from the saved state, holds its work, and is kept.
                (Found::Ours { token: true, .. }, true) | (_, false) => Action::Clear { then_drop },
                // Its folder, but its token gone (a deletion cut short, or a session's doing):
                // nothing says what's in it is taskman's to take.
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
                // The close goes on: its final import runs again, for a generation of its own.
                (_, Found::Ours { sealed: false, .. }) => Action::Keep,
                (_, Found::Ours { token, sealed: true }) => Action::Kept {
                    seal: sealable(record, *token, true),
                    why: "its folder was closed off, so nothing more could be fetched from it"
                        .into(),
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
        // Deleted, as the user was told they may: only a folder seen to be gone, its parent there,
        // and not as a drive that isn't mounted leaves it.
        Stage::Kept
            if seen.at_path == Found::Absent
                && seen.removing == Found::Absent
                && seen.unmounted.is_none() =>
        {
            Action::Forget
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

/// What's said of a folder at `record`'s path that's taskman's but holds more than it put there
/// first (a session's work, a clone cut short), which only the user may delete; `retry`: Enter
/// makes the clone again once it's gone.
#[cfg(target_os = "linux")]
pub fn holds(record: &Record, retry: bool) -> String {
    let then =
        if retry { "press Enter to try again" } else { "taskman forgets it at its next start" };
    format!(
        "{} has more in it than taskman put there first, so it's kept: look at it, delete it \
         yourself if nothing there is wanted, and {then}",
        crate::untrusted::path(&record.path)
    )
}

/// Whether `r`'s saved identity has a birth time, which tells its folder from a new one on the
/// same inode without its token.
#[cfg(target_os = "linux")]
pub fn has_birth(r: &Record) -> bool {
    r.identity.is_some_and(|i| i.birth.is_some())
}

/// What's at `record`'s path and its removal name, looked at without following a link: each a
/// folder whose identity is the record's or not, and for one that is, whether its `.git` holds the
/// record's token.
#[cfg(target_os = "linux")]
pub fn observe(record: &Record) -> Seen {
    let Some(parent) = record.real.parent() else {
        let none = Found::Unknown("its path has no parent".into());
        return Seen { at_path: none.clone(), removing: none, device: None, unmounted: None };
    };
    let dir = match open_dir(None, parent.as_os_str()) {
        Ok(d) => d,
        // Maybe a drive that isn't mounted: what's on it can't be told.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let why =
                Found::Unknown(format!("{} isn't there; is its drive mounted?", untrusted(parent)));
            return Seen { at_path: why.clone(), removing: why, device: None, unmounted: None };
        }
        Err(e) => {
            let why = Found::Unknown(format!("couldn't look in {}: {e}", untrusted(parent)));
            return Seen { at_path: why.clone(), removing: why, device: None, unmounted: None };
        }
    };
    let name = record.real.file_name().unwrap_or_default();
    let look = |name: &OsStr| match open_dir(Some(&dir), name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (Found::Absent, None),
        // A file or a link where the folder was: not the record's.
        Err(e)
            if e.raw_os_error() == Some(libc::ENOTDIR) || e.raw_os_error() == Some(libc::ELOOP) =>
        {
            (Found::Other, None)
        }
        Err(e) => {
            (Found::Unknown(format!("couldn't look at {}: {e}", untrusted(&record.path))), None)
        }
        Ok(folder) => match (record.identity, identity(&folder)) {
            (Some(saved), Ok(now)) if same(&saved, &now) => {
                let token = holds_token(&folder, &record.token);
                (Found::Ours { token, sealed: closed_off(&folder) }, now.device)
            }
            (_, Err(e)) => {
                (Found::Unknown(format!("couldn't look at {}: {e}", untrusted(&record.path))), None)
            }
            _ => (Found::Other, None),
        },
    };
    let (at_path, device) = look(name);
    let unmounted = (at_path == Found::Absent).then(|| unmounted(record, &dir, parent)).flatten();
    Seen { at_path, removing: look(OsStr::new(&record.removing_name())).0, device, unmounted }
}

/// Why `record`'s folder, absent from `parent` (open as `dir`), may be on a drive that isn't
/// mounted rather than deleted (`Seen::unmounted`).
#[cfg(target_os = "linux")]
fn unmounted(record: &Record, dir: &OwnedFd, parent: &Path) -> Option<String> {
    let repo = &record.owner.repo;
    if !repo.is_dir() {
        return Some(format!("{} isn't there either; is its drive mounted?", untrusted(repo)));
    }
    let saved = record.identity.and_then(|i| i.device)?;
    let now = identity(dir).ok()?.device?;
    (saved.boot == now.boot && saved.dev != now.dev).then(|| {
        format!("{} is on another drive than it was; is its drive mounted?", untrusted(parent))
    })
}

fn untrusted(p: &Path) -> String {
    crate::untrusted::path(p)
}

/// Whether `now` is the identity `saved` (`Identity`): the same inode, the same birth time when
/// one was saved, and the same device when both were seen in the same boot.
fn same(saved: &Identity, now: &Identity) -> bool {
    let device = match (saved.device, now.device) {
        (Some(a), Some(b)) if a.boot == b.boot => a.dev == b.dev,
        _ => true,
    };
    saved.ino == now.ino && saved.birth.is_none_or(|birth| now.birth == Some(birth)) && device
}

/// Whether the open folder `fd` is closed off: no permission at all.
#[cfg(target_os = "linux")]
fn closed_off(fd: &OwnedFd) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(file) = fd.try_clone().map(std::fs::File::from) else { return false };
    file.metadata().is_ok_and(|m| m.permissions().mode() & 0o7777 == 0)
}

/// Whether the folder `folder`'s `.git` holds `token` in `TOKEN_FILE`, each opened without
/// following a link.
#[cfg(target_os = "linux")]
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
#[cfg(target_os = "linux")]
pub fn open_dir(dir: Option<&OwnedFd>, name: &OsStr) -> io::Result<OwnedFd> {
    let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    crate::jail::open_at(dir, name, flags)
}

/// The identity of the open folder `fd`: its inode, its birth time where the system gives one,
/// and its device in this boot, where the boot can be told.
#[cfg(target_os = "linux")]
pub fn identity(fd: &OwnedFd) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::File::from(fd.try_clone()?);
    let m = file.metadata()?;
    let device = boot().map(|boot| Device { dev: m.dev(), boot });
    Ok(Identity { ino: m.ino(), birth: birth(fd), device })
}

/// This boot's id (`/proc/sys/kernel/random/boot_id`, a UUID), as two halves; None where it can't
/// be read, which leaves devices uncompared.
#[cfg(target_os = "linux")]
fn boot() -> Option<[u64; 2]> {
    // Only an answer is kept: a read that failed (EMFILE, say) is tried again next time.
    static BOOT: std::sync::OnceLock<[u64; 2]> = std::sync::OnceLock::new();
    if let Some(boot) = BOOT.get() {
        return Some(*boot);
    }
    let read = || {
        let text = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let hex: String = text.trim().chars().filter(|c| *c != '-').collect();
        let half = |h: &str| u64::from_str_radix(h, 16).ok();
        (hex.len() == 32 && hex.is_ascii()).then_some(())?;
        Some([half(&hex[..16])?, half(&hex[16..])?])
    };
    let boot = read()?;
    Some(*BOOT.get_or_init(|| boot))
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
    /// it's off. The lock is held only to copy out the shared list, never while a file is read.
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

    /// `allowed` for this guard.
    pub fn allowed_with(&self, repo: &Path, dir: &Path) -> io::Result<()> {
        self.allowed_all(&[repo, dir])
    }

    /// Whether git may run with every one of `folders` as its project, folder or git folder.
    fn allowed_all(&self, folders: &[&Path]) -> io::Result<()> {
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
        for p in folders {
            // Compared as written, so only a full path with no `..`: `.` would resolve against
            // the process's folder, which for a hook is where the CLI started it.
            let parent = p.components().any(|c| c == std::path::Component::ParentDir);
            if !p.is_absolute() || parent {
                return Err(refused(format!(
                    "git isn't run in {}: taskman can't tell it apart from sandboxed sessions' \
                     clones, as it isn't a full path",
                    crate::untrusted::path(p)
                )));
            }
            if let Some(at) = inside(&paths, p) {
                return Err(shown(at));
            }
        }
        Ok(())
    }

    /// The record's folder `folder` is at, in or around, as written or resolved, if any: what
    /// `then` says of it; Err too when the records can't be read, as `doing` can't be told safe.
    fn near(
        &self,
        folder: &Path,
        doing: &str,
        then: impl Fn(&Path) -> String,
    ) -> Result<(), String> {
        let paths = self.paths().map_err(|why| {
            format!(
                "taskman couldn't read its saved state to tell which folders are sandboxed \
                 sessions' own ({why}), so it {doing} until it can"
            )
        })?;
        let Some(paths) = paths.filter(|p| !p.is_empty()) else { return Ok(()) };
        let at = paths.iter().find(|(path, real)| overlap(path, folder) || overlap(real, folder));
        at.map_or(Ok(()), |(at, _)| Err(then(at)))
    }
}

/// The record whose folder holds `p`, as written or resolved, if one does.
fn inside<'a>(paths: &'a [(PathBuf, PathBuf)], p: &Path) -> Option<&'a Path> {
    paths.iter().find(|(path, real)| p.starts_with(path) || p.starts_with(real)).map(|(a, _)| &**a)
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

/// The folder of record `id`'s own beside its clone, in the state folder `state`: the jail's home,
/// its config entries, caches and outbox (`sandbox::cage`), and nothing of the clone's.
pub fn own_folder(state: &Path, id: &str) -> PathBuf {
    own_folders(state).join(id)
}

/// The folder that holds every record's own folder (`own_folder`).
pub fn own_folders(state: &Path) -> PathBuf {
    state.join("clones")
}

/// Where record `id`'s session keeps its transcripts: its own copy of the CLI's `projects` folder,
/// which the cage shows at the CLI's (`sandbox::cage::Places::config`), never the user's.
pub fn transcripts(state: &Path, id: &str) -> PathBuf {
    own_folder(state, id).join("config").join("projects")
}

/// Record `id`'s outbox (`outbox`), in its own folder (`own_folder`).
pub fn outbox(state: &Path, id: &str) -> PathBuf {
    own_folder(state, id).join("outbox")
}

/// Has the guard refuse every git call: a sandboxed session's hook, which runs in its jail and
/// runs no git. Not a records file, which the session could write in its outbox.
pub fn guard_refusing() {
    let why = "a sandboxed session's hook runs no git".to_string();
    with_guard(|g| g.set(Source::Given(Err(why))));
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
/// asks it for every call, with the paths as given, and again (`allowed_resolved`) with the
/// folders it has resolved to pin git's (`git::pinned`): the folder, the project's, and its git
/// and common folders, which a link or a `.git` file can put anywhere. It compares paths only,
/// and looks at nothing on the disk: it never waits, and never refuses git outside every clone.
/// Only folders are looked at, never the arguments: a fetch from a clone must go through the jail
/// (`jail::upload_pack`), never `git fetch <clone>`, which would run `git-upload-pack` on the
/// host in the clone's repository.
pub fn allowed(repo: &Path, dir: &Path) -> io::Result<()> {
    with_guard(|g| g.allowed_with(repo, dir))
}

/// `allowed` for the folders git is to be pinned to, each resolved (`git::pinned`).
pub fn allowed_resolved(folders: &[&Path]) -> io::Result<()> {
    with_guard(|g| g.allowed_all(folders))
}

/// Why nothing of taskman's may remove `folder` (a worktree's), if so: it holds a sandboxed
/// session's clone or is inside one, and `git worktree remove --force` would delete it whatever
/// it holds.
pub fn clear_of(folder: &Path) -> Result<(), String> {
    let shown = crate::untrusted::path(folder);
    with_guard(|g| {
        g.near(folder, "removes nothing", |at| {
            format!(
                "{shown} isn't removed: a sandboxed session's own clone is at {}",
                untrusted(at)
            )
        })
    })
}

/// Why `folder` can't be a project's or a worktree's, if so: it's at, in or around a sandboxed
/// session's clone, where git of taskman's mustn't run. Given resolved, as it comes in (the
/// project form's folder, a worktree's): the other way round, `check_path` keeps a clone from
/// them.
pub fn apart(folder: &Path) -> Result<(), String> {
    let shown = crate::untrusted::path(folder);
    with_guard(|g| {
        g.near(folder, "adds no folder", |at| {
            format!(
                "{shown} is at, in or around a sandboxed session's own clone, at {}; pick \
                 another folder",
                untrusted(at)
            )
        })
    })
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
    use std::time::Duration;

    /// git with none of the developer's environment but `PATH`, and no configuration of theirs
    /// or the system's.
    pub(crate) fn isolated_git() -> std::process::Command {
        let mut cmd = std::process::Command::new("git");
        cmd.env_clear().env("PATH", std::env::var_os("PATH").unwrap_or_default());
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        cmd
    }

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
            identity: Some(Identity { ino: 2, birth: Some((3, 4)), device: None }),
            branch: "eng-52".into(),
            default: "main".into(),
            start: Some("abc".into()),
            stage,
            sealed: false,
            adopted: false,
            extra: Default::default(),
        }
    }

    fn seen(at_path: Found, removing: Found) -> Seen {
        Seen { at_path, removing, device: None, unmounted: None }
    }

    fn ours(token: bool) -> Found {
        Found::Ours { token, sealed: false }
    }

    /// Each stage's way out after a crash.
    #[test]
    fn recovers_each_stage() {
        use Found::*;
        let none = seen(Absent, Absent);
        let theirs = seen(ours(true), Absent);
        let other = seen(Other, Absent);
        // Reserved: run again, or dropped with no ticket.
        assert_eq!(recover(&record(Stage::Reserved), true, &none), Action::Keep);
        assert_eq!(recover(&record(Stage::Reserved), false, &none), Action::Drop);
        // Cloning: what it made is cleared, only if it holds nothing more (`folder::clear`), and
        // it's made again, or dropped with no ticket.
        let cloning = record(Stage::Cloning);
        assert_eq!(recover(&cloning, true, &theirs), Action::Clear { then_drop: false });
        assert_eq!(recover(&cloning, false, &theirs), Action::Clear { then_drop: true });
        assert_eq!(recover(&cloning, true, &none), Action::Retry { why: None });
        assert_eq!(recover(&cloning, false, &none), Action::Drop);
        assert!(matches!(recover(&cloning, true, &other), Action::Retry { why: Some(_) }));
        // Its folder without the token (a deletion cut short after the token went, or a
        // session's doing) is kept: nothing says what's in it is taskman's.
        let tokenless = seen(ours(false), Absent);
        assert!(matches!(recover(&cloning, true, &tokenless), Action::Retry { why: Some(_) }));
        assert!(matches!(recover(&cloning, false, &tokenless), Action::Leave(_)));
        // With no ticket, a folder that can't be told for its own is left, and said, not
        // forgotten.
        let left = recover(&cloning, false, &other);
        assert!(matches!(&left, Action::Leave(why) if why.contains("can't tell")), "{left:?}");
        // No identity saved: cleared only on its token, holding nothing more.
        let unsaved = Record { identity: None, ..cloning.clone() };
        assert_eq!(recover(&unsaved, true, &other), Action::Clear { then_drop: false });
        // Abandoned: cleared, then dropped; left when it can't be told.
        let abandoned = record(Stage::Abandoned);
        assert_eq!(recover(&abandoned, true, &theirs), Action::Clear { then_drop: true });
        assert_eq!(recover(&abandoned, true, &none), Action::Drop);
        assert!(matches!(recover(&abandoned, true, &other), Action::Leave(_)));
        // Ready: stays, or closes with no ticket.
        assert_eq!(recover(&record(Stage::Ready), true, &theirs), Action::Keep);
        assert_eq!(recover(&record(Stage::Ready), false, &theirs), Action::Close);
        // Closing: a removal under way is finished; its own folder closes on; one closed off is
        // kept as it is; another or nothing there is kept, open.
        let closing = record(Stage::Closing);
        let removing = seen(Absent, ours(false));
        assert_eq!(recover(&closing, true, &removing), Action::FinishRemoving);
        assert_eq!(recover(&closing, true, &theirs), Action::Keep);
        assert_eq!(recover(&closing, false, &theirs), Action::Keep);
        let shut = seen(Found::Ours { token: false, sealed: true }, Absent);
        assert!(matches!(recover(&closing, true, &shut), Action::Kept { seal: true, .. }));
        assert!(matches!(recover(&closing, true, &other), Action::Kept { seal: false, .. }));
        assert!(matches!(recover(&closing, true, &none), Action::Kept { seal: false, .. }));
        // Kept: closed off when it isn't, by identity, at its path or where a removal left it.
        assert_eq!(recover(&record(Stage::Kept), true, &theirs), Action::Seal(At::Path));
        let sealed = Record { sealed: true, ..record(Stage::Kept) };
        assert_eq!(recover(&sealed, true, &theirs), Action::Keep);
        assert_eq!(recover(&record(Stage::Kept), true, &other), Action::Keep);
        // Kept, its folder gone: forgotten, sealed or not; one that can't be seen is waited on.
        assert_eq!(recover(&record(Stage::Kept), true, &none), Action::Forget);
        assert_eq!(recover(&sealed, true, &none), Action::Forget);
        // Unless it may be on a drive that isn't mounted: kept, unsaid.
        let unmounted = Seen { unmounted: Some("is its drive mounted?".into()), ..none.clone() };
        assert_eq!(recover(&record(Stage::Kept), true, &unmounted), Action::Keep);
        assert_eq!(recover(&sealed, true, &unmounted), Action::Keep);
        let left_removing = seen(Absent, ours(false));
        assert_eq!(recover(&record(Stage::Kept), true, &left_removing), Action::Seal(At::Removing));
    }

    /// With no birth time saved, a kept folder is closed off only when its token is still there,
    /// or it's closed off already: a folder made later on a reused inode isn't.
    #[test]
    fn seals_without_a_birth_time_only_by_token() {
        let mut kept = record(Stage::Kept);
        kept.identity = Some(Identity { ino: 2, birth: None, device: None });
        assert_eq!(recover(&kept, true, &seen(ours(true), Found::Absent)), Action::Seal(At::Path));
        assert_eq!(recover(&kept, true, &seen(ours(false), Found::Absent)), Action::Keep);
        let shut = seen(Found::Ours { token: false, sealed: true }, Found::Absent);
        assert_eq!(recover(&kept, true, &shut), Action::Seal(At::Path));
        let mut closing = kept.clone();
        closing.stage = Stage::Closing;
        let found = seen(ours(false), Found::Absent);
        assert_eq!(recover(&closing, true, &found), Action::Keep);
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
        let identities = [
            None,
            Some(Identity { ino: 2, birth: None, device: None }),
            record(Stage::Kept).identity,
        ];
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
                                    "{stage:?} {owned} {at_path:?} {removing:?} {identity:?} \
                                     {sealed}: {a:?}"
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
                                    // On its token, or with no identity to tell by, where the
                                    // step asks for the token.
                                    Action::Clear { .. } => assert!(
                                        matches!(stage, Stage::Cloning | Stage::Abandoned)
                                            && (identity.is_none()
                                                || matches!(at_path, Ours { token: true, .. })),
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
                                    // Only a kept record, with nothing left of its folder.
                                    Action::Forget => assert!(
                                        stage == Stage::Kept
                                            && *at_path == Absent
                                            && *removing == Absent,
                                        "{case}"
                                    ),
                                    // A close goes on only in its own folder, open.
                                    Action::Keep if stage == Stage::Closing => assert!(
                                        matches!(at_path, Ours { sealed: false, .. })
                                            && !matches!(removing, Ours { .. }),
                                        "{case}"
                                    ),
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
        r.owner.repo = root.join("acme");
        std::fs::create_dir_all(&r.owner.repo).unwrap();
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
        // Absent, with its repository gone too: maybe a drive that isn't mounted, its mount
        // point left empty.
        std::fs::remove_dir(&r.path).unwrap();
        assert_eq!(observe(&r).unmounted, None);
        let repo = std::mem::replace(&mut r.owner.repo, root.join("gone"));
        let why = observe(&r).unmounted.unwrap();
        assert!(why.ends_with("gone isn't there either; is its drive mounted?"), "{why}");
        r.owner.repo = repo;
        // Or its parent on another device than the record's, in this boot; in another boot the
        // number says nothing.
        let mut id = r.identity.unwrap();
        let device = id.device.unwrap();
        id.device = Some(Device { dev: device.dev + 1, ..device });
        r.identity = Some(id);
        let why = observe(&r).unmounted.unwrap();
        assert!(why.ends_with("is on another drive than it was; is its drive mounted?"), "{why}");
        id.device =
            Some(Device { dev: device.dev + 1, boot: [device.boot[0] ^ 1, device.boot[1]] });
        r.identity = Some(id);
        assert_eq!(observe(&r).unmounted, None);
        // Its parent gone, as a drive that isn't mounted: nothing can be told.
        r.real = root.join("unmounted/c");
        assert!(matches!(observe(&r).at_path, Found::Unknown(why) if why.contains("mounted")));
    }

    /// `owner_of` looks at nothing on the drive with no records, and counts a record's own folder
    /// of taskman's as its clone.
    #[test]
    fn a_folder_is_a_clones_by_its_path_or_its_own_folder() {
        let file = crate::store::scratch::dir().join("a-file");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "").unwrap();
        let under = file.join("web-ENG-5");
        assert_eq!(owner_of(&under, &[]), Ok(None));
        let r = record(Stage::Ready);
        assert!(owner_of(&under, std::slice::from_ref(&r)).is_err());
        let own = own_folder(&crate::store::state_dir(), &r.id).join("home");
        for f in [r.path.join("src"), own] {
            assert_eq!(owner_of(&f, std::slice::from_ref(&r)), Ok(Some(&r)), "{f:?}");
        }
        let other = crate::store::state_dir().join("clones/fedcba9876543210/home");
        assert_eq!(owner_of(&other, std::slice::from_ref(&r)), Ok(None));
    }

    /// A folder's identity is its inode, birth time and device: within the boot it was seen in, a
    /// folder with the same inode and birth time on another device (a mount over the path) isn't
    /// the record's; after a reboot, when a device can be renumbered (btrfs, device-mapper,
    /// NFS), or for a record saved without one, the device isn't compared, and the inode, birth
    /// time and token decide. Without a birth time, its inode, and what acts on it also needs the
    /// token (`sealable`).
    #[test]
    fn an_identity_is_its_inode_birth_and_device_within_a_boot() {
        let device = Some(Device { dev: 7, boot: [1, 2] });
        let saved = Identity { ino: 2, birth: Some((3, 4)), device };
        assert!(same(&saved, &saved));
        assert!(!same(&saved, &Identity { ino: 5, ..saved }));
        assert!(!same(&saved, &Identity { birth: Some((3, 5)), ..saved }));
        assert!(!same(&saved, &Identity { birth: None, ..saved }));
        // The same inode and birth time on another device, in the same boot.
        let other = Some(Device { dev: 8, boot: [1, 2] });
        assert!(!same(&saved, &Identity { device: other, ..saved }));
        // After a reboot: the device renumbered, the inode and birth time the folder's own.
        let rebooted = Some(Device { dev: 8, boot: [1, 3] });
        assert!(same(&saved, &Identity { device: rebooted, ..saved }));
        assert!(!same(&saved, &Identity { device: rebooted, ino: 5, ..saved }));
        // Saved without one, or looked at where the boot can't be told.
        assert!(same(&Identity { device: None, ..saved }, &saved));
        assert!(same(&saved, &Identity { device: None, ..saved }));
        let bare = Identity { birth: None, ..saved };
        assert!(same(&bare, &Identity { birth: Some((7, 8)), ..bare }));
        assert!(!same(&bare, &Identity { ino: 5, ..bare }));
        // After a reboot on NFS, without a birth time: the identity is the record's, and the
        // token decides.
        let mut kept = record(Stage::Kept);
        kept.identity = Some(Identity { device: rebooted, ..bare });
        assert!(!sealable(&kept, false, false));
        assert!(sealable(&kept, true, false));
    }

    /// A record's device is saved again as seen in this boot only once the folder at its path is
    /// its own by its token too, in a boot other than its device's or with none saved; otherwise
    /// nothing changes.
    #[test]
    fn a_device_is_renewed_in_a_new_boot_once_the_token_matches() {
        let then = Device { dev: 7, boot: [1, 2] };
        let now = Device { dev: 9, boot: [1, 3] };
        let mut r = record(Stage::Ready);
        r.identity = Some(Identity { ino: 2, birth: Some((3, 4)), device: Some(then) });
        let seen = |at_path: Found, device: Option<Device>| Seen {
            at_path,
            removing: Found::Absent,
            device,
            unmounted: None,
        };
        let ours = |token| Found::Ours { token, sealed: false };
        let renewed = renewed(&r, &seen(ours(true), Some(now)));
        assert_eq!(renewed, Some(Identity { device: Some(now), ..r.identity.unwrap() }));
        assert_eq!(super::renewed(&r, &seen(ours(false), Some(now))), None, "no token");
        assert_eq!(super::renewed(&r, &seen(Found::Other, Some(now))), None);
        assert_eq!(super::renewed(&r, &seen(ours(true), None)), None, "the boot unknown");
        let same_boot = Device { dev: 7, ..then };
        assert_eq!(super::renewed(&r, &seen(ours(true), Some(same_boot))), None);
        r.identity = r.identity.map(|i| Identity { device: None, ..i });
        assert!(super::renewed(&r, &seen(ours(true), Some(now))).is_some(), "saved without one");
    }

    /// A record reads back with every field it had and any it didn't know; an identity with a
    /// field this build doesn't know is refused, not read short.
    #[test]
    fn a_record_reads_back_whole() {
        let mut r = record(Stage::Kept);
        r.sealed = true;
        let mut value = serde_json::to_value(&r).unwrap();
        value["later"] = serde_json::json!({"a": 1});
        // A field an earlier build wrote and this one doesn't: its session's temporary folder.
        value["temp"] = serde_json::json!("0123456789abcdef");
        value["owner"]["also"] = serde_json::json!(true);
        let back: Record = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), value);
        assert_eq!(Record { extra: Default::default(), ..back.clone() }.identity, r.identity);
        value["identity"]["fsid"] = serde_json::json!(1);
        assert!(serde_json::from_value::<Record>(value).is_err());
    }

    fn read(records: &[serde_json::Value]) -> Records {
        serde_json::from_value(serde_json::Value::Array(records.to_vec())).unwrap()
    }

    /// Records read from a saved state are sorted: those with ids and tokens as taskman makes
    /// them, a project's full path and an id of their own are used; any other is held, written
    /// back as it was, its folder still guarded. A path that isn't a full one refuses the state,
    /// as which folders to guard can't be told.
    #[test]
    fn sorts_records_as_read() {
        let good = record(Stage::Ready);
        let value = |r: &Record| serde_json::to_value(r).unwrap();
        let read_one = read(&[value(&good)]);
        assert_eq!((read_one.ok.len(), read_one.held.len(), read_one.check()), (1, 0, Ok(())));
        let mut broken = value(&good);
        broken["stage"] = "melted".into();
        for bad in [
            value(&Record { id: "../../etc".into(), ..good.clone() }),
            value(&Record { id: "0123456789ABCDEF".into(), ..good.clone() }),
            value(&Record { token: "short".into(), ..good.clone() }),
            value(&Record {
                owner: Owner { repo: "acme".into(), ..good.owner.clone() },
                ..good.clone()
            }),
            broken,
        ] {
            let read = read(std::slice::from_ref(&bad));
            assert!(read.ok.is_empty() && read.held.len() == 1, "{bad}");
            assert_eq!(read.check(), Ok(()), "{bad}");
            let guard = &read.held[0].guard;
            assert_eq!((&guard.path, &guard.real), (&good.path, &good.real));
            assert!(guard.id.is_empty() || guard.id == good.id, "{guard:?}");
            assert_eq!(serde_json::to_value(&read).unwrap(), serde_json::json!([bad]));
        }
        for bad in [
            Record { path: "relative/c".into(), ..good.clone() },
            Record { real: "relative/c".into(), ..good.clone() },
            Record { token: "short".into(), path: "relative/c".into(), ..good.clone() },
        ] {
            assert!(read(&[value(&bad)]).check().is_err(), "{bad:?}");
        }
        // Two with one id: neither is used, both kept.
        let twins = read(&[value(&good), value(&good)]);
        assert!(twins.ok.is_empty() && twins.held.len() == 2);
        assert_eq!(twins.held[0].why, "another has its id");
        assert_eq!(twins.held(&good.id), Some(&twins.held[0]));
        assert_eq!(twins.guards().len(), 2);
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
            // Resolved as `check` does: the temporary folder is reached through a link on macOS
            // (/var), and git writes a git folder's path resolved.
            let real = resolved(path).unwrap_or_else(|_| path.to_path_buf());
            check_path_with(path, &real, records, &near, drives, |_| Ok(()))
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
        let why = check(&inside, &[], &project, &[]).unwrap_err();
        assert!(why.contains("inside the project at") && why.contains("Delete that"), "{why}");
        // The home folder, or one around it, as a project leaves no place under home: it says so.
        let in_home = crate::store::home().join("src/acme-ENG-52");
        for (project, what) in [
            (crate::store::home(), "~ is your whole home folder, so"),
            (PathBuf::from("/home"), "/home holds your whole home folder, so"),
        ] {
            let why = check_path_with(
                &in_home,
                &in_home,
                &[],
                &Near { projects: &[project], worktrees: &[], private: &[] },
                &[],
                |_| Ok(()),
            )
            .unwrap_err();
            assert!(why.contains(what) && why.contains("as a normal session"), "{why}");
        }
        assert_eq!(around_home(&crate::store::home().join("src")), None);
        assert_eq!(around_home(Path::new("/srv")), None);
        assert!(check(&root, &[], &project, &[]).unwrap_err().contains("project"));
        let drive = [root.join("clones")];
        assert!(check(&path, &[], &[], &drive).unwrap_err().contains("Windows"));
        let taken = root.join("clones/taken");
        assert!(check(&taken, &[], &[], &[]).unwrap_err().contains("already"));
        // A project whose .git is a file: its git folder, elsewhere, is the project's too.
        let git_dir = root.join("elsewhere/acme.git");
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        let made = isolated_git()
            .env("HOME", &root)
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
        // One whose git folders can't be found refuses every path, wherever they'd be: gone,
        // a .git naming nothing, or part of a git folder in it.
        let gone = [root.join("gone")];
        let why = check(&path, &[], &gone, &[]).unwrap_err();
        assert!(why.contains("couldn't find the git folders"), "{why}");
        // A folder-only project holds no git: only its own folder is kept apart.
        let plain = root.join("plain");
        std::fs::create_dir_all(plain.join("notes")).unwrap();
        assert_eq!(check(&path, &[], std::slice::from_ref(&plain), &[]), Ok(()));
        let why = check(&plain.join("clone"), &[], std::slice::from_ref(&plain), &[]).unwrap_err();
        assert!(why.contains("inside the project at"), "{why}");
        // What git could take for a repository refuses: a `.git`, or a `HEAD` with `refs` or a
        // `commondir`, which names where its objects and refs are. Any one of a git folder's
        // entries alone doesn't.
        let entries: [(&[&str], bool); 6] = [
            (&[".git"], true),
            (&["HEAD", "refs"], true),
            (&["HEAD", "commondir"], true),
            (&["HEAD"], false),
            (&["objects"], false),
            (&["refs"], false),
        ];
        for (names, refused) in entries {
            let folder = |name: &&str| matches!(*name, "objects" | "refs");
            for name in names {
                let at = plain.join(name);
                if folder(name) {
                    std::fs::create_dir(&at).unwrap();
                } else {
                    std::fs::write(&at, "gitdir: /nowhere\n").unwrap();
                }
            }
            let got = check(&path, &[], std::slice::from_ref(&plain), &[]);
            match got {
                Err(why) if refused => {
                    assert!(why.contains("couldn't find the git folders"), "{names:?}: {why}");
                }
                got => assert_eq!(got.is_err(), refused, "{names:?}: {got:?}"),
            }
            for name in names {
                let at = plain.join(name);
                if folder(name) {
                    std::fs::remove_dir(&at).unwrap();
                } else {
                    std::fs::remove_file(&at).unwrap();
                }
            }
        }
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
        let both = read(&[serde_json::to_value(&a).unwrap(), serde_json::to_value(&b).unwrap()]);
        assert_eq!((both.ok.len(), both.check()), (2, Ok(())));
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

    /// With no records, or off, the guard refuses nothing; with one, git at or under its folder,
    /// as written or resolved, and nothing else.
    #[test]
    fn the_guard_compares_paths_as_given() {
        let p = Path::new("/work/acme");
        given(&[]).allowed_with(p, p).unwrap();
        let off = Guard::new();
        off.set(Source::Off);
        off.allowed_with(p, Path::new("/c/clone")).unwrap();
        let one = given(&[("/c/clone", "/real/clone")]);
        assert!(one.allowed_with(Path::new("/c/clone/x"), p).is_err());
        assert!(one.allowed_with(p, Path::new("/real/clone")).is_err());
        assert!(one.allowed_with(p, Path::new("/c/clone-2")).is_ok(), "a sibling's name");
        assert!(one.allowed_with(p, Path::new("/c")).is_ok(), "the folder around it");
        assert!(one.allowed_with(p, p).is_ok());
        // A path it can't compare as written, only while there are records.
        for odd in [".", "clone", "/c/x/../clone", "/work/acme/.."] {
            assert!(one.allowed_with(p, Path::new(odd)).is_err(), "{odd}");
            assert!(one.allowed_with(Path::new(odd), p).is_err(), "{odd}");
            given(&[]).allowed_with(p, Path::new(odd)).unwrap();
        }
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
            std::thread::spawn(move || g.allowed_with(&dir, &dir))
        };
        let e = worker.join().unwrap().unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    }

    /// The guard refuses git at or under a record's folder, as written or resolved, through
    /// `git::run` itself, and every call when the saved state can't be read, is newer, or is one
    /// an earlier development build wrote. A link into a clone is the caller's to resolve.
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
        let real = std::fs::canonicalize(&link).unwrap();
        for dir in [root.join("clone"), root.join("clone/sub"), real.join("sub")] {
            let e = allowed(&project, &dir).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{}", dir.display());
        }
        // Through git::run, on a repository git would otherwise run in.
        // The test's own git, apart from the developer's: none of their environment, no
        // configuration of theirs or the system's, and no hooks.
        let git = |dir: &Path, args: &[&str]| {
            let mut cmd = isolated_git();
            cmd.env("HOME", &root).args(["-c", "core.hooksPath=/dev/null", "-C"]).arg(dir);
            let o = cmd.args(["-c", "user.name=t", "-c", "user.email=t@e"]).args(args).output();
            assert!(o.unwrap().status.success(), "{args:?}");
        };
        git(&root.join("clone"), &["init", "-q"]);
        let e = crate::git::run(&real, &["status"], Duration::from_secs(10)).unwrap_err();
        assert!(crate::git::refused(&e) && e.to_string().contains("own clone"), "{e}");
        // Paths outside the clone that lead into it, as resolved: the link itself, and projects
        // whose `.git` is a link or a `gitdir:` file into the clone's.
        let by_link = root.join("by-link");
        std::fs::create_dir_all(&by_link).unwrap();
        std::os::unix::fs::symlink(root.join("clone/.git"), by_link.join(".git")).unwrap();
        let by_file = root.join("by-file");
        std::fs::create_dir_all(&by_file).unwrap();
        let gitdir = format!("gitdir: {}\n", root.join("clone/.git").display());
        std::fs::write(by_file.join(".git"), gitdir).unwrap();
        for at in [&link, &by_link, &by_file] {
            let e = crate::git::run(at, &["status"], Duration::from_secs(10)).unwrap_err();
            let shown = at.display();
            assert!(crate::git::refused(&e) && e.to_string().contains("own clone"), "{shown}: {e}");
        }
        // One naming a folder in the clone that isn't there names nothing, as git reads it: it's
        // refused before any comparison.
        let by_missing = root.join("by-missing");
        std::fs::create_dir_all(&by_missing).unwrap();
        let gitdir = format!("gitdir: {}\n", root.join("clone/.git/missing").display());
        std::fs::write(by_missing.join(".git"), gitdir).unwrap();
        let e = crate::git::run(&by_missing, &["status"], Duration::from_secs(10)).unwrap_err();
        assert!(crate::git::refused(&e) && e.to_string().contains("isn't there"), "{e}");
        // A worktree's record, which git is given as its folder, a link into the clone's.
        let acme = root.join("acme");
        std::fs::create_dir_all(&acme).unwrap();
        git(&acme, &["init", "-q"]);
        git(&acme, &["commit", "-q", "--allow-empty", "-m", "x"]);
        let wt = root.join("wt");
        git(&acme, &["worktree", "add", "-q", &wt.to_string_lossy()]);
        let record = acme.join(".git/worktrees/wt");
        std::fs::remove_dir_all(&record).unwrap();
        std::os::unix::fs::symlink(root.join("clone/.git"), &record).unwrap();
        let gitdir = format!("{}\n", wt.join(".git").display());
        std::fs::write(root.join("clone/.git/gitdir"), gitdir).unwrap();
        let e = crate::git::run_in(&acme, &wt, &["status"], Duration::from_secs(10)).unwrap_err();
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
        hand_over(&[Record {
            path: "/w/clones/c".into(),
            real: "/real/clones/c".into(),
            ..record(Stage::Ready)
        }]);
        assert!(clear_of(Path::new("/w/clones")).unwrap_err().contains("/w/clones/c"));
        assert!(clear_of(Path::new("/w/clones/c/sub")).is_err());
        assert!(clear_of(Path::new("/real")).is_err());
        assert_eq!(clear_of(Path::new("/w/wt")), Ok(()));
        hand_over(&[]);
        assert_eq!(clear_of(Path::new("/w/clones")), Ok(()));
        forget_guard();
    }

    /// A project's or worktree's folder can't be at, in or around a clone, as written or
    /// resolved.
    #[test]
    fn no_folder_taskman_works_in_is_near_a_clone() {
        hand_over(&[Record {
            path: "/w/clones/c".into(),
            real: "/real/clones/c".into(),
            ..record(Stage::Ready)
        }]);
        for p in ["/w/clones", "/w/clones/c/sub", "/real/clones/c", "/real"] {
            assert!(apart(Path::new(p)).unwrap_err().contains("pick another"), "{p}");
        }
        assert_eq!(apart(Path::new("/w/clones/c2")), Ok(()));
        forget_guard();
    }
}
