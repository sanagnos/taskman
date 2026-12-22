//! The messages taskman carries between sessions itself, for a CLI whose sessions have no way of
//! their own to message each other (`Cli::queue_args`): `taskman send` leaves one with the TUI,
//! which stores it here and tells the session it's for that it's waiting (`app::messages`), with
//! one fixed line (`wake_up`). The text is only ever in its own file, which goes once it's read.
//!
//! A message is two files in its session's folder: `<id>.json`, what taskman keeps of it
//! (`Message`), which only the TUI writes, and `<id>.txt`, its text, which whoever reads it to
//! the session renames to `<id>.read` and empties. That mark is how taskman knows it was read
//! (`state`).

use crate::store;
use serde::{Deserialize, Serialize};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// The longest message, in bytes: a few pages. Anything longer is better in a file or the ticket.
pub const MAX_TEXT: usize = 16 * 1024;
/// How long a message waits to be read before it's dropped: over a weekend, not for ever.
pub const KEEP_SECS: i64 = 7 * 24 * 3600;

/// How many times a session is woken for one message. More than one is for a session that was
/// stopped, or moved to another conversation, before it read it.
pub const MOST_WAKES: u32 = 5;

/// What taskman keeps of a message besides its text.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Message {
    /// Its number, which the wake-up names it by.
    pub id: u64,
    /// The key of the ticket or agent it's for, as saved: a folder's name can stand for two.
    pub to: String,
    /// The key of the session that sent it; None from a command outside taskman's sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// That session's name as it was then, for its reader's log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// A note of taskman's own about message N, not the sender's words (`app::messages`). It
    /// never leads to another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<u64>,
    /// When it was sent, Unix time.
    pub sent: i64,
    /// Its sender has had its one note, or needs none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub noted: bool,
    /// How many times its session's CLI has taken a wake-up for it (`MOST_WAKES`).
    #[serde(default)]
    pub wakes: u32,
}

/// The one line a session is told of message `id` with. Fixed words and a number: whatever the
/// sender wrote is never typed, queued or put on a command line.
pub fn wake_up(id: u64) -> String {
    format!(
        "taskman: message {id} from another agent is waiting; read it with the taskman \
         read_message tool."
    )
}

fn root() -> PathBuf {
    store::state_dir().join("messages")
}

/// The messages waiting for `key` in the project at `repo`: named as its status file is.
fn folder(repo: &Path, key: &str) -> PathBuf {
    let status = store::status_file_in(&root(), repo, key);
    status.with_extension("")
}

fn record(repo: &Path, key: &str, id: u64) -> PathBuf {
    folder(repo, key).join(format!("{id}.json"))
}

fn text(repo: &Path, key: &str, id: u64) -> PathBuf {
    folder(repo, key).join(format!("{id}.txt"))
}

/// Where message `id`'s text goes once its session has it, emptied: the record that it was read,
/// which a text that's gone for another reason isn't.
fn read_mark(repo: &Path, key: &str, id: u64) -> PathBuf {
    folder(repo, key).join(format!("{id}.read"))
}

/// The number for the next message to `key`, past `last`, the highest taskman holds. Numbers go
/// up across the whole state folder, so a session's conversation never holds two of the same; one
/// whose files are there is skipped, as the counter isn't synced and a crash can take it back.
fn next_id(repo: &Path, key: &str, last: u64) -> Result<u64, String> {
    let counter = root().join("last");
    let counted: u64 =
        std::fs::read_to_string(&counter).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let id = (last.max(counted).saturating_add(1)..)
        .find(|&id| !record(repo, key, id).exists() && !text(repo, key, id).exists())
        .ok_or("no message number is left")?;
    store::write_unsynced(&counter, id.to_string().as_bytes())
        .map_err(|e| format!("{}: {e}", store::tilde(&counter)))?;
    Ok(id)
}

/// Stores a message to `to` from a session, given as its key and name, the text first: one with no
/// record is no message. Err when either can't be written, with nothing of it left. `last` as for
/// `next_id`.
pub fn store(
    repo: &Path,
    to: &str,
    from: Option<(&str, &str)>,
    note: Option<u64>,
    body: &str,
    now: i64,
    last: u64,
) -> Result<Message, String> {
    store::private_dir(&root()).map_err(|e| format!("{}: {e}", store::tilde(&root())))?;
    let id = next_id(repo, to, last)?;
    let (from, by) = from.map(|(key, name)| (key.to_string(), name.to_string())).unzip();
    let m = Message { id, to: to.to_string(), from, by, note, sent: now, noted: false, wakes: 0 };
    let path = text(repo, to, id);
    store::write_atomic(&path, body.as_bytes())
        .map_err(|e| format!("{}: {e}", store::tilde(&path)))
        .and_then(|()| save(repo, &m))
        .inspect_err(|_| remove(repo, &m))?;
    Ok(m)
}

/// Saves what taskman keeps of `m`.
pub fn save(repo: &Path, m: &Message) -> Result<(), String> {
    let path = record(repo, &m.to, m.id);
    let json = serde_json::to_vec(m).map_err(|e| e.to_string())?;
    store::write_atomic(&path, &json).map_err(|e| format!("{}: {e}", store::tilde(&path)))
}

/// A message being read, its text locked: two conversations of a session told of the same one
/// (Codex's `/new`) don't both get it. The lock goes with this, or with a reader that's killed,
/// and then the message still waits.
pub struct Reading {
    pub m: Message,
    pub text: String,
    path: PathBuf,
    lock: std::fs::File,
}

impl Reading {
    /// Its session has the text: it goes, which tells taskman so. Renamed first, which a full
    /// disk or being killed can't leave half done. False when it couldn't: the message is still to
    /// be read.
    pub fn done(self) -> bool {
        let mark = self.path.with_extension("read");
        if std::fs::rename(&self.path, &mark).is_err() {
            return false;
        }
        // taskman may have removed it by now: never made again.
        let _ = std::fs::OpenOptions::new().write(true).truncate(true).open(&mark);
        true
    }
}

/// Unlocked, not only closed: a process started meanwhile has the descriptor too until it runs its
/// program, and would hold the lock with it.
impl Drop for Reading {
    fn drop(&mut self) {
        // SAFETY: flock on a descriptor this struct owns; it reads or writes no memory.
        unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// What asking for a message finds.
pub enum Opened {
    Here(Reading),
    /// Another reader has it, and may yet leave it unread, or it can't be read just now.
    Busy,
    /// It's there, and its file can't be opened: which, and why.
    Unreadable(String),
    /// It was read, is too old, or never was this session's.
    Gone,
}

/// Message `id` for the session `key`, while it waits to be read. Any other session's number
/// finds nothing.
pub fn open(repo: &Path, key: &str, id: u64) -> Opened {
    let (m, mut file, path) = match waiting(repo, key, id) {
        Ok(Some(found)) => found,
        Ok(None) => return Opened::Gone,
        Err(e) => return Opened::Unreadable(e),
    };
    // SAFETY: flock on a descriptor this function owns; it reads or writes no memory.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Opened::Busy;
    }
    let mut bytes = Vec::new();
    // The one that held the lock before may have read it since the file was opened.
    if !path.exists() {
        return Opened::Gone;
    }
    if std::io::Read::read_to_end(&mut file, &mut bytes).is_err() {
        return Opened::Busy;
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Opened::Here(Reading { m, text, path, lock: file })
}

/// Message `id` to `key`, its text's file and where that is, if it's there. Err names a file that
/// is and can't be opened.
fn waiting(
    repo: &Path,
    key: &str,
    id: u64,
) -> Result<Option<(Message, std::fs::File, PathBuf)>, String> {
    fn found<T>(path: &Path, opened: std::io::Result<T>) -> Result<Option<T>, String> {
        match opened {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", store::tilde(path))),
        }
    }
    let path = record(repo, key, id);
    let Some(json) = found(&path, std::fs::read(&path))? else { return Ok(None) };
    let Some(m) =
        serde_json::from_slice::<Message>(&json).ok().filter(|m| m.to == key && m.id == id)
    else {
        return Ok(None);
    };
    let path = text(repo, key, id);
    Ok(found(&path, std::fs::File::open(&path))?.map(|file| (m, file, path)))
}

/// What became of a message.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Waits,
    Read,
    /// Its text is gone, and nobody read it.
    Gone,
}

/// A folder that can't be looked into says nothing: the message waits.
pub fn state(repo: &Path, m: &Message) -> State {
    let there = |path: PathBuf| path.try_exists().unwrap_or(true);
    // The text first: one read between the two looks has its mark by the second.
    if there(text(repo, &m.to, m.id)) {
        State::Waits
    } else if there(read_mark(repo, &m.to, m.id)) {
        State::Read
    } else {
        State::Gone
    }
}

/// Its record first: a mark that went before it would leave a message that reads as lost.
pub fn remove(repo: &Path, m: &Message) {
    for path in [record, text, read_mark].map(|file| file(repo, &m.to, m.id)) {
        let _ = std::fs::remove_file(path);
    }
}

/// The messages saved for `key`, oldest first.
pub fn saved(repo: &Path, key: &str) -> Vec<Message> {
    let Ok(entries) = std::fs::read_dir(folder(repo, key)) else { return Vec::new() };
    let mut found: Vec<Message> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .filter(|m: &Message| m.to == key)
        .collect();
    found.sort_by_key(|m| m.id);
    found
}

/// Removes every message to `key`, whose ticket closed. By their records, as another key's can
/// share the folder.
pub fn remove_all(repo: &Path, key: &str) {
    for m in saved(repo, key) {
        remove(repo, &m);
    }
    // Only an empty one goes.
    let _ = std::fs::remove_dir(folder(repo, key));
}

/// Moves message `m` to its session's new key `new`: its record there first, then its
/// text. Err leaves it where it was.
pub fn rename(repo: &Path, m: &Message, new: &str) -> Result<Message, String> {
    let moved = Message { to: new.into(), ..m.clone() };
    save(repo, &moved)?;
    let (from, to) = (text(repo, &m.to, m.id), text(repo, new, m.id));
    if let Err(e) = std::fs::rename(&from, &to) {
        let _ = std::fs::remove_file(record(repo, new, m.id));
        return Err(format!("{}: {e}", store::tilde(&from)));
    }
    let _ = std::fs::remove_file(record(repo, &m.to, m.id));
    Ok(moved)
}

/// Removes at `now` what no open ticket would: messages older than one is kept, by when they were
/// sent, but for those in `held`, left by a ticket closed while taskman couldn't remove them; and
/// files as old with no record, left by a crash.
pub fn sweep(held: &[u64], now: i64) {
    let old = |path: &Path| {
        let sent = std::fs::read(path.with_extension("json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Message>(&bytes).ok())
            .map(|m| m.sent);
        let written = || {
            let time = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
            i64::try_from(time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()
        };
        sent.or_else(written).is_some_and(|at| now.saturating_sub(at) > KEEP_SECS)
    };
    let kept = |path: &Path| {
        let id = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok());
        id.is_some_and(|id| held.contains(&id))
    };
    let inside = |dir: &Path| {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        entries.map(|e| e.path()).collect::<Vec<_>>()
    };
    for session in inside(&root()).iter().flat_map(|project| inside(project)) {
        // Looked at together: a message's record says how old its text is.
        let files = inside(&session).into_iter().filter(|f| !kept(f) && old(f));
        for file in files.collect::<Vec<_>>() {
            let _ = std::fs::remove_file(file);
        }
        // Only an empty one goes.
        let _ = std::fs::remove_dir(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const REPO: &str = "/src/acme";

    fn send(to: &str, body: &str) -> Message {
        store(REPO.as_ref(), to, Some(("acme-lead", "lead")), None, body, 100, 0).unwrap()
    }

    #[test]
    fn a_message_is_its_own_private_files_until_read() {
        let repo = Path::new(REPO);
        let (a, b) = (send("ENG-61", "first"), send("ENG-61", "second"));
        assert!(b.id > a.id);
        for path in [record(repo, "ENG-61", a.id), text(repo, "ENG-61", a.id)] {
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(&root()), 0o700);
        }
        let kept = std::fs::read_to_string(record(repo, "ENG-61", a.id)).unwrap();
        assert!(!kept.contains("first"), "the text is in its own file only: {kept}");

        assert_eq!(state(repo, &a), State::Waits);
        let Opened::Here(first) = open(repo, "ENG-61", a.id) else { panic!("it waits") };
        assert!(matches!(open(repo, "ENG-61", a.id), Opened::Busy), "one reader at a time");
        assert_eq!((first.text.as_str(), &first.m), ("first", &a));
        // Let go unread, it's there again, whoever else has the descriptor still.
        let _forked = first.lock.try_clone().unwrap();
        drop(first);
        let Opened::Here(first) = open(repo, "ENG-61", a.id) else { panic!("it waits again") };
        first.done();
        assert!(matches!(open(repo, "ENG-61", a.id), Opened::Gone));
        assert_eq!((state(repo, &a), state(repo, &b)), (State::Read, State::Waits));
        // The mark that it was read doesn't keep what it said.
        assert_eq!(std::fs::read(read_mark(repo, "ENG-61", a.id)).unwrap(), b"");
        // A text that's gone any other way wasn't read.
        let lost = send("ENG-61", "third");
        std::fs::remove_file(text(repo, "ENG-61", lost.id)).unwrap();
        assert_eq!(state(repo, &lost), State::Gone);
        remove(repo, &lost);
        assert_eq!(saved(repo, "ENG-61"), [a.clone(), b.clone()]);
        remove(repo, &a);
        assert_eq!(saved(repo, "ENG-61"), [b]);
        remove_all(repo, "ENG-61");
        assert_eq!(saved(repo, "ENG-61"), []);
        assert!(!folder(repo, "ENG-61").exists(), "nothing is left");
    }

    /// Two keys can share a folder's name, so a record says whose it is, and closing one leaves
    /// the other's; and a number is never given twice, the counter lost included.
    #[test]
    fn numbers_and_owners_dont_mix() {
        let repo = Path::new(REPO);
        let a = send("ENG.61", "a");
        assert_eq!(folder(repo, "ENG.61"), folder(repo, "ENG_61"));
        assert_eq!(saved(repo, "ENG_61"), []);
        std::fs::remove_file(root().join("last")).unwrap();
        let b = send("ENG.61", "b");
        assert_ne!(a.id, b.id);
        send("ENG_61", "c");
        remove_all(repo, "ENG_61");
        assert_eq!(saved(repo, "ENG_61"), []);
        assert_eq!((state(repo, &a), state(repo, &b)), (State::Waits, State::Waits));
    }

    #[test]
    fn a_message_that_cant_be_written_leaves_nothing() {
        let repo = Path::new(REPO);
        std::fs::create_dir_all(folder(repo, "ENG-61").parent().unwrap()).unwrap();
        // A file where the session's folder goes.
        std::fs::write(folder(repo, "ENG-61"), "").unwrap();
        assert!(store(repo, "ENG-61", None, None, "text", 100, 0).is_err());
        assert_eq!(saved(repo, "ENG-61"), []);
    }

    #[test]
    fn a_renamed_agent_keeps_its_messages() {
        let repo = Path::new(REPO);
        let m = send("acme-lead", "hello");
        let moved = rename(repo, &m, "acme-boss").unwrap();
        assert_eq!(
            (saved(repo, "acme-lead"), saved(repo, "acme-boss")),
            (vec![], vec![moved.clone()])
        );
        assert_eq!(moved, Message { to: "acme-boss".into(), ..m });
        assert_eq!(state(repo, &moved), State::Waits);
        // One that can't be moved stays as it was.
        let status = folder(repo, "acme-chief");
        std::fs::write(&status, "").unwrap();
        assert!(rename(repo, &moved, "acme-chief").is_err());
        assert_eq!(state(repo, &moved), State::Waits);
        assert_eq!(saved(repo, "acme-boss"), [moved]);
    }

    #[test]
    fn what_is_left_behind_goes_once_its_old() {
        let repo = Path::new(REPO);
        let at = |sent| store(repo, "ENG-61", None, None, "text", sent, 0).unwrap();
        let now = 2 * KEEP_SECS;
        let (old, held, new) = (at(100), at(100), at(now - KEEP_SECS));
        // A record saved again later is no newer a message, and its text goes with it only.
        save(repo, &Message { wakes: 2, ..new.clone() }).unwrap();
        // A text with no record, of a crash long ago.
        let orphan = text(repo, "ENG-61", 999);
        std::fs::write(&orphan, "").unwrap();
        let file = std::fs::File::options().write(true).open(&orphan).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100)).unwrap();
        sweep(&[held.id], now);
        assert_eq!(
            saved(repo, "ENG-61").iter().map(|m| m.id).collect::<Vec<_>>(),
            [held.id, new.id]
        );
        assert_eq!((state(repo, &held), state(repo, &new)), (State::Waits, State::Waits));
        assert!(!orphan.exists() && !text(repo, "ENG-61", old.id).exists());
    }
}
