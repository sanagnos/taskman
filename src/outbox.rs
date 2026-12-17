//! A sandboxed session's outbox: the one folder of taskman's its jail can write, where its hooks
//! and status line leave what the TUI needs of it. Everything in it is the session's to write, so
//! the TUI reads each file as ASCII digits or one word from a fixed set, up to `MOST` bytes, never
//! following a link and never waiting on a pipe; anything else reads as nothing, as the session
//! writes the folder. It has no folders: a name in it is a file or nothing, so no read goes through
//! a link the session put there, and the folder itself is a mount point in the jail, which the
//! session can't move.
//!
//! - `state`: what its last hook said it's doing, one of `WORDS`;
//! - `stop`: how many turns its Stop hook has seen end, which the TUI takes as a turn's end
//!   whenever it changes, whatever it changes to (a forged or reset counter is one more);
//! - `background`: the tasks the last turn's end said still run;
//! - `cost.<conversation>`: what one conversation of the current start has cost, in millionths of
//!   a dollar, a file per conversation so `/clear` can't move one's cost onto another;
//! - `limits.at`, `limits.api_ms`, `limits.<minutes>.used` (hundredths of a percent) and
//!   `limits.<minutes>.resets`: the account's usage limits as the status line last read them.
//!
//! The jail ends with its CLI (`--die-with-parent`, and its process namespace with its first
//! process), so nothing of an earlier start writes here after the next one starts, and each start
//! clears all but the Stop counter first (`clear_start`, on the preflight's worker).

use std::io::Read;
use std::path::{Path, PathBuf};

/// The most of any one file read.
pub const MOST: u64 = 4096;

/// The most conversations' costs read for one start, and the most of the folder's names looked
/// at to find them, so a session that fills it costs the TUI no more than this.
const MOST_COSTS: usize = 64;
const MOST_NAMES: usize = 256;

/// The most one reading of a conversation's cost counts for, in millionths of a dollar: a forged
/// number moves the spend by no more than this.
pub const COST_MOST: u64 = 500_000_000;

/// The most transcripts' folders, and files in each, looked at for the conversation.
const MOST_FOLDERS: usize = 16;
const MOST_TRANSCRIPTS: usize = 256;

/// The states a hook may write, as `status_file::HookState` names them.
pub const WORDS: [&str; 5] = ["idle", "working", "needs", "done", "ended"];

/// The windows the status line notes limits for, by length in minutes.
pub const WINDOWS: [i64; 2] = [300, 10080];

/// The file's bytes, read as the TUI reads anything here: a regular file, opened without following
/// a link or waiting, up to `MOST` bytes. None for anything else.
fn bounded(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(MOST + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MOST).then_some(bytes)
}

/// The number in `path`: ASCII digits only, at most 19 of them, so it fits.
pub fn number(path: &Path) -> Option<u64> {
    digits(&bounded(path)?)
}

fn digits(bytes: &[u8]) -> Option<u64> {
    let ok = !bytes.is_empty() && bytes.len() <= 19 && bytes.iter().all(u8::is_ascii_digit);
    std::str::from_utf8(bytes).ok().filter(|_| ok)?.parse().ok()
}

/// The word in `path`, if it's one of `WORDS`.
pub fn word(path: &Path) -> Option<&'static str> {
    let bytes = bounded(path)?;
    WORDS.into_iter().find(|w| w.as_bytes() == bytes)
}

/// Whether `name` is shaped like a conversation's id as Claude Code makes one: a UUID, lowercase.
pub fn conversation(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

/// What a sandboxed session's outbox holds, as the TUI reads it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Said {
    pub state: Option<&'static str>,
    pub stop: Option<u64>,
    pub background: Option<u64>,
}

/// The outbox at `dir`.
pub fn read(dir: &Path) -> Said {
    Said {
        state: word(&dir.join("state")),
        stop: number(&dir.join("stop")),
        background: number(&dir.join("background")),
    }
}

/// The costs in the outbox at `dir`: each conversation's name and cost, at most `COST_MOST`, for
/// at most `MOST_COSTS` of them among its first `MOST_NAMES` names; a name that isn't a
/// conversation's, or a file that isn't a number, is passed over.
pub fn costs(dir: &Path) -> Vec<(String, u64)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten().take(MOST_NAMES) {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_prefix("cost.")) else { continue };
        if !conversation(id) {
            continue;
        }
        if let Some(cost) = number(&entry.path()) {
            out.push((id.to_string(), cost.min(COST_MOST)));
        }
        if out.len() == MOST_COSTS {
            break;
        }
    }
    out.sort();
    out
}

/// The usage limits in the outbox at `dir`, as the status line noted them: when, the API time
/// that tells a new reading from one repeated, and each window's use (hundredths of a percent)
/// and reset. Only windows that can be a limit as of its time (`limits::Window::plausible`), and
/// none dated after `now`: None without one, or without a time.
pub fn limits(dir: &Path, now: i64) -> Option<crate::limits::Reading> {
    let at = i64::try_from(number(&dir.join("limits.at"))?).ok()?;
    if at > now.saturating_add(crate::limits::FUTURE) {
        return None;
    }
    let mut windows = Vec::new();
    for minutes in WINDOWS {
        let Some(used) = number(&dir.join(format!("limits.{minutes}.used"))) else { continue };
        let resets = number(&dir.join(format!("limits.{minutes}.resets")));
        let resets_at = resets.and_then(|r| i64::try_from(r).ok());
        // At most 100%, as no window is used past it, so a forged number can't show more.
        let used = f64::from(u32::try_from(used.min(10_000)).unwrap_or(10_000)) / 100.0;
        let window = crate::limits::Window { minutes, resets_at, used };
        if window.plausible(at) {
            windows.push(window);
        }
    }
    (!windows.is_empty()).then(|| crate::limits::Reading {
        api_ms: number(&dir.join("limits.api_ms")),
        at,
        cli: crate::store::Cli::Claude.label().to_string(),
        windows,
        ..Default::default()
    })
}

/// The folder at `path`, opened without following a link or waiting.
fn open_folder(path: &Path) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_NONBLOCK)
        .open(path)
        .ok()
}

/// The path that names folder `opened` itself, so what's read through it is what was opened,
/// even if its name is given to a link meanwhile.
fn through(opened: &std::fs::File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", opened.as_raw_fd()))
}

/// At most `most` of the names in folder `opened`.
fn names_in(opened: &std::fs::File, most: usize) -> Vec<std::ffi::OsString> {
    let Ok(entries) = std::fs::read_dir(through(opened)) else { return Vec::new() };
    entries.flatten().take(most).map(|e| e.file_name()).collect()
}

/// The conversation a sandboxed session holds now, from its transcripts in its own config folder
/// (`projects`, the per-clone one the jail shows as the CLI's): the most recently written of the
/// files named `<conversation>.jsonl` in its folders, by name and time alone, never read. At most
/// so many folders and files looked at, each folder opened without following a link.
pub fn latest_conversation(projects: &Path) -> Option<String> {
    let mut best: Option<(std::time::SystemTime, String)> = None;
    let top = open_folder(projects)?;
    for folder in names_in(&top, MOST_FOLDERS * 4).into_iter().take(MOST_FOLDERS) {
        let Some(opened) = open_folder(&through(&top).join(&folder)) else { continue };
        let here = through(&opened);
        for name in names_in(&opened, MOST_TRANSCRIPTS) {
            let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) else { continue };
            // Not followed: a link's own time, and only a regular file counts.
            let Ok(meta) = std::fs::symlink_metadata(here.join(&name)) else { continue };
            if !conversation(id) || !meta.is_file() {
                continue;
            }
            let Ok(at) = meta.modified() else { continue };
            if best.as_ref().is_none_or(|(t, _)| at > *t) {
                best = Some((at, id.to_string()));
            }
        }
    }
    best.map(|(_, id)| id)
}

/// Where a sandboxed session's transcript of conversation `sid` is, in its own config folder
/// (`projects`, `clone::transcripts`), so a restart resumes it: found by name alone, as
/// `latest_conversation` looks, a regular file in one of so many folders, never read.
pub fn transcript(projects: &Path, sid: &str) -> Option<PathBuf> {
    if !conversation(sid) {
        return None;
    }
    let top = open_folder(projects)?;
    let name = format!("{sid}.jsonl");
    for folder in names_in(&top, MOST_FOLDERS * 4).into_iter().take(MOST_FOLDERS) {
        let Some(opened) = open_folder(&through(&top).join(&folder)) else { continue };
        let found = std::fs::symlink_metadata(through(&opened).join(&name));
        if found.is_ok_and(|m| m.is_file()) {
            return Some(projects.join(folder).join(name));
        }
    }
    None
}

/// Clears what a start leaves for the TUI to take as its own: everything in the outbox at `dir`
/// but the Stop counter, which the TUI compares with what it last saw. Before the session starts,
/// so nothing writes meanwhile, and on a worker, as a session can leave any number of names.
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(dead_code, reason = "only a sandboxed start clears an outbox, on Linux")
)]
pub fn clear_start(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)?.flatten() {
        if entry.file_name() == "stop" {
            continue;
        }
        // Not followed: a link goes, never what it leads to.
        match entry.file_type() {
            Ok(t) if t.is_dir() => std::fs::remove_dir_all(entry.path())?,
            _ => std::fs::remove_file(entry.path())?,
        }
    }
    Ok(())
}

/// Writes `text` to `path` whole: to a name of this process's own beside it, then renamed over
/// it, so the TUI never reads half of it.
fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, path)
}

/// What a sandboxed session's hook leaves in its outbox at `dir` for a record it wrote: the
/// state's word, the background tasks, and one more on the Stop counter at a turn's end.
pub fn publish(dir: &Path, rec: &crate::status_file::Record, stop: bool) -> std::io::Result<()> {
    use crate::status_file::HookState;
    let word = match rec.state {
        HookState::Idle | HookState::Unknown => "idle",
        HookState::Working => "working",
        HookState::Needs => "needs",
        HookState::Done => "done",
        HookState::Ended => "ended",
    };
    match rec.background {
        Some(n) => write(&dir.join("background"), &n.to_string())?,
        None => {
            let _ = std::fs::remove_file(dir.join("background"));
        }
    }
    if stop {
        let next = number(&dir.join("stop")).unwrap_or(0).wrapping_add(1);
        write(&dir.join("stop"), &next.to_string())?;
    }
    write(&dir.join("state"), word)
}

/// What a sandboxed session's status line leaves in its outbox at `dir`: a conversation's cost,
/// and the limits it read.
pub fn note_cost(dir: &Path, conversation_id: &str, cost: u64) -> std::io::Result<()> {
    if !conversation(conversation_id) {
        return Ok(());
    }
    write(&dir.join(format!("cost.{conversation_id}")), &cost.to_string())
}

/// A percentage in whole hundredths, from 0 to 10000.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to 0..=10000 and rounded first; NaN becomes 0"
)]
fn hundredths(percent: f64) -> u16 {
    (percent.clamp(0.0, 100.0) * 100.0).round() as u16
}

/// The usage limits `reading` in the outbox at `dir` (`limits`).
pub fn note_limits(dir: &Path, reading: &crate::limits::Reading) -> std::io::Result<()> {
    let at = |name: &str| dir.join(format!("limits.{name}"));
    for w in &reading.windows {
        if !WINDOWS.contains(&w.minutes) {
            continue;
        }
        let used = hundredths(w.used);
        write(&at(&format!("{}.used", w.minutes)), &used.to_string())?;
        match w.resets_at.and_then(|r| u64::try_from(r).ok()) {
            Some(r) => write(&at(&format!("{}.resets", w.minutes)), &r.to_string())?,
            None => {
                let _ = std::fs::remove_file(at(&format!("{}.resets", w.minutes)));
            }
        }
    }
    match reading.api_ms {
        Some(ms) => write(&at("api_ms"), &ms.to_string())?,
        None => {
            let _ = std::fs::remove_file(at("api_ms"));
        }
    }
    // Last: the TUI reads none of it without the time.
    write(&at("at"), &reading.at.max(0).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status_file::{HookState, Record};
    use proptest::prelude::*;

    fn dir(name: &str) -> PathBuf {
        let d = crate::store::scratch::dir().join(name);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_hook_record_reads_back_as_its_word_and_counts_stops() {
        let d = dir("outbox-publish");
        let mut rec = Record { state: HookState::Working, ..Default::default() };
        publish(&d, &rec, false).unwrap();
        assert_eq!(read(&d), Said { state: Some("working"), stop: None, background: None });
        rec.state = HookState::Done;
        rec.background = Some(2);
        publish(&d, &rec, true).unwrap();
        publish(&d, &rec, true).unwrap();
        assert_eq!(read(&d), Said { state: Some("done"), stop: Some(2), background: Some(2) });
        // Nothing of the writes is left beside them.
        let mut names: Vec<_> =
            std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
        names.sort();
        assert_eq!(names, ["background", "state", "stop"]);
        // A start clears all but the counter, whatever the session left: a folder, a link and
        // many names, the link's target untouched.
        let kept = dir("outbox-publish-elsewhere").join("kept");
        std::fs::write(&kept, "the user's").unwrap();
        std::os::unix::fs::symlink(&kept, d.join("cost.x")).unwrap();
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        for i in 0..2000 {
            std::fs::write(d.join(format!("junk{i}")), "").unwrap();
        }
        clear_start(&d).unwrap();
        assert_eq!(read(&d), Said { state: None, stop: Some(2), background: None });
        let names: Vec<_> =
            std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, ["stop"]);
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "the user's");
    }

    /// Whatever the session puts there, the TUI reads a word, a number or nothing.
    #[test]
    fn reads_only_digits_and_known_words() {
        let d = dir("outbox-hostile");
        let state = d.join("state");
        for (text, want) in [
            (&b"done"[..], Some("done")),
            (b"done\n", None),
            (b"DONE", None),
            (b"working; rm -rf /", None),
            (b"", None),
        ] {
            std::fs::write(&state, text).unwrap();
            assert_eq!(word(&state), want, "{text:?}");
        }
        let stop = d.join("stop");
        for (text, want) in [
            (&b"42"[..], Some(42)),
            (b"-1", None),
            (b"42\n", None),
            (b"4 2", None),
            (b"99999999999999999999", None),
            (b"18446744073709551615", None),
        ] {
            std::fs::write(&stop, text).unwrap();
            assert_eq!(number(&stop), want, "{text:?}");
        }
        // Too long, though digits: nothing.
        std::fs::write(&stop, "1".repeat(usize::try_from(MOST).unwrap() + 1)).unwrap();
        assert_eq!(number(&stop), None);
        // 10 MB of garbage: nothing, and not read whole.
        std::fs::write(&stop, vec![b'x'; 10 << 20]).unwrap();
        assert_eq!(number(&stop), None);
        // A link, a folder and a pipe: nothing, and no wait.
        std::fs::remove_file(&stop).unwrap();
        std::os::unix::fs::symlink(d.join("state"), &stop).unwrap();
        assert_eq!(number(&stop), None);
        std::fs::remove_file(&stop).unwrap();
        std::fs::create_dir(&stop).unwrap();
        assert_eq!(number(&stop), None);
        std::fs::remove_dir(&stop).unwrap();
        let fifo = std::ffi::CString::new(stop.to_str().unwrap()).unwrap();
        // SAFETY: a valid C string for a path in the test's own folder.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(number(&stop), None);
    }

    #[test]
    fn costs_are_per_conversation_and_only_by_their_ids() {
        let d = dir("outbox-costs");
        let one = "0d7f3c2e-6f0b-4a39-9c51-1f2e3d4c5b6a";
        let two = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
        note_cost(&d, one, 1500).unwrap();
        note_cost(&d, two, 20).unwrap();
        note_cost(&d, "../../escape", 9).unwrap();
        std::fs::write(d.join("cost.not-an-id"), "7").unwrap();
        // Not an id either, where the file system tells the case apart: on macOS's it names the same
        // file as `one`'s.
        let upper = d.join(format!("cost.{}", one.to_uppercase()));
        if !upper.exists() {
            std::fs::write(&upper, "7").unwrap();
        }
        assert_eq!(costs(&d), [(one.to_string(), 1500), (two.to_string(), 20)]);
        assert!(!d.join("escape").exists() && !d.parent().unwrap().join("escape").exists());
        // A forged amount counts for no more than one reading may.
        note_cost(&d, two, 9_999_999_999_999_999_999).unwrap();
        assert_eq!(costs(&d)[1], (two.to_string(), COST_MOST));
        // Many: only so many read.
        for i in 0..200 {
            let id = format!("{i:08x}-0000-4000-8000-000000000000");
            std::fs::write(d.join(format!("cost.{id}")), "1").unwrap();
        }
        assert_eq!(costs(&d).len(), MOST_COSTS);
    }

    #[test]
    fn limits_read_back_as_noted() {
        let d = dir("outbox-limits");
        let reading = crate::limits::Reading {
            api_ms: Some(1234),
            at: 1_800_000_000,
            cli: "Claude".into(),
            windows: vec![
                crate::limits::Window { minutes: 300, resets_at: Some(1_800_003_600), used: 42.5 },
                crate::limits::Window { minutes: 10080, resets_at: None, used: 7.0 },
            ],
            ..Default::default()
        };
        let now = reading.at + 60;
        assert_eq!(limits(&d, now), None, "none noted");
        note_limits(&d, &reading).unwrap();
        let back = limits(&d, now).unwrap();
        assert_eq!((back.at, back.api_ms), (reading.at, reading.api_ms));
        assert_eq!(back.windows, reading.windows);
        assert_eq!(back.cli, crate::store::Cli::Claude.label());
        // A forged use past 100% shows as 100%.
        std::fs::write(d.join("limits.300.used"), "999999").unwrap();
        assert_eq!(limits(&d, now).unwrap().windows[0].used, 100.0);
        // A reset further out than the window allows isn't a limit's.
        std::fs::write(d.join("limits.300.resets"), "9000000000000000000").unwrap();
        assert_eq!(limits(&d, now).unwrap().windows.len(), 1, "the forged window was taken");
        std::fs::write(d.join("limits.10080.resets"), "9000000000000000000").unwrap();
        assert_eq!(limits(&d, now), None, "no window that can be a limit");
        // Nor is a reading dated after now.
        note_limits(&d, &reading).unwrap();
        std::fs::write(d.join("limits.300.resets"), "1800003600").unwrap();
        assert!(limits(&d, now).is_some());
        assert_eq!(limits(&d, reading.at - 3600), None, "a reading from the future was taken");
        // Through a link, nothing.
        std::fs::rename(d.join("limits.at"), d.join("at-real")).unwrap();
        std::os::unix::fs::symlink(d.join("at-real"), d.join("limits.at")).unwrap();
        assert_eq!(limits(&d, now), None);
    }

    /// A restart finds the transcript of the conversation it resumes by its name, as a regular
    /// file in a folder of `projects`: not through a link, and never for a name that isn't a
    /// conversation's.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_conversations_transcript_is_found_by_its_name_alone() {
        let d = dir("outbox-transcript").join("projects");
        let one = "0d7f3c2e-6f0b-4a39-9c51-1f2e3d4c5b6a";
        assert_eq!(transcript(&d, one), None, "no folder");
        let folder = d.join("-work-clones-ENG-52");
        std::fs::create_dir_all(&folder).unwrap();
        assert_eq!(transcript(&d, one), None);
        std::fs::write(folder.join(format!("{one}.jsonl")), "{}").unwrap();
        assert_eq!(transcript(&d, one), Some(folder.join(format!("{one}.jsonl"))));
        // A name that isn't a conversation's, which could lead out of the folder.
        std::fs::write(d.join("x.jsonl"), "{}").unwrap();
        assert_eq!(transcript(&d, "../x"), None);
        // A link isn't one, nor a folder that's a link.
        let two = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
        std::os::unix::fs::symlink("/etc/passwd", folder.join(format!("{two}.jsonl"))).unwrap();
        assert_eq!(transcript(&d, two), None);
        let elsewhere = dir("outbox-transcript-elsewhere");
        let three = "c0ffee00-0000-4000-8000-000000000000";
        std::fs::write(elsewhere.join(format!("{three}.jsonl")), "{}").unwrap();
        std::os::unix::fs::symlink(&elsewhere, d.join("-linked")).unwrap();
        assert_eq!(transcript(&d, three), None);
    }

    // Folders are read through their descriptors (`through`), as on Linux, the feature's platform.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_latest_conversation_is_the_last_written_transcript_by_its_name() {
        let d = dir("outbox-transcripts").join("projects");
        let one = "0d7f3c2e-6f0b-4a39-9c51-1f2e3d4c5b6a";
        let two = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d";
        assert_eq!(latest_conversation(&d), None, "no folder");
        std::fs::create_dir_all(d.join("-work-clones-ENG-52")).unwrap();
        let at = |name: &str, secs: u64| {
            let path = d.join("-work-clones-ENG-52").join(name);
            std::fs::write(&path, "{}").unwrap();
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
        };
        at(&format!("{one}.jsonl"), 1_000);
        at(&format!("{two}.jsonl"), 2_000);
        // Newer, but not a conversation's name.
        at("notes.jsonl", 3_000);
        // Uppercase, and not another's name: a disk that ignores case would take it for that one.
        at("ABCDEF01-2345-4678-9ABC-DEF012345678.jsonl", 3_000);
        assert_eq!(latest_conversation(&d).as_deref(), Some(two));
        // A link isn't one, however new.
        std::os::unix::fs::symlink(
            "/etc/passwd",
            d.join("-work-clones-ENG-52")
                .join(format!("{}.jsonl", "b".repeat(8) + "-0000-4000-8000-000000000000")),
        )
        .unwrap();
        assert_eq!(latest_conversation(&d).as_deref(), Some(two));
        // Nor is a folder that's a link, however new what it leads to.
        let elsewhere = dir("outbox-transcripts-elsewhere");
        let three = "c0ffee00-0000-4000-8000-000000000000";
        std::fs::write(elsewhere.join(format!("{three}.jsonl")), "{}").unwrap();
        std::os::unix::fs::symlink(&elsewhere, d.join("-linked")).unwrap();
        assert_eq!(latest_conversation(&d).as_deref(), Some(two));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        /// Any bytes read as a number are digits that print back as themselves.
        #[test]
        fn any_bytes_are_a_number_only_when_digits(
            bytes in prop::collection::vec(any::<u8>(), 0..24)
        ) {
            match digits(&bytes) {
                Some(n) => prop_assert_eq!(n.to_string().into_bytes().len() <= bytes.len(), true),
                None => prop_assert!(bytes.is_empty() || bytes.len() > 19
                    || !bytes.iter().all(u8::is_ascii_digit)
                    || std::str::from_utf8(&bytes).unwrap().parse::<u64>().is_err()),
            }
        }

        #[test]
        fn a_conversation_id_is_a_lowercase_uuid(name in "[0-9a-fA-F-]{30,40}") {
            if conversation(&name) {
                prop_assert_eq!(name.len(), 36);
                prop_assert!(!name.chars().any(|c| c.is_ascii_uppercase()));
            }
        }
    }
}
