//! A sandboxed session's outbox: the one folder of taskman's its jail can write, where its hooks
//! and status line leave what the TUI needs of it. Everything in it is the session's to write, so
//! the TUI reads each file as ASCII digits or one word from a fixed set, up to `MOST` bytes, never
//! following a link and never waiting on a pipe; anything else reads as nothing (spec S2, S3).
//!
//! - `state`: what its last hook said it's doing, one of `WORDS`;
//! - `stop`: how many turns its Stop hook has seen end, which the TUI takes as a turn's end
//!   whenever it changes, whatever it changes to (a forged or reset counter is one more);
//! - `background`: the tasks the last turn's end said still run;
//! - `cost/<conversation>`: what one conversation of the current start has cost, in millionths of
//!   a dollar, a file per conversation so `/clear` can't move one's cost onto another;
//! - `limits/at`, `limits/api_ms`, `limits/<minutes>.used` (hundredths of a percent) and
//!   `limits/<minutes>.resets`: the account's usage limits as the status line last read them.
//!
//! The jail ends with its CLI (`--die-with-parent`, and its process namespace with its first
//! process), so nothing of an earlier start writes here after the next one starts, and the TUI
//! clears `state` and the costs at each start (`clear_start`).

use std::io::Read;
use std::path::{Path, PathBuf};

/// The most of any one file read.
pub const MOST: u64 = 4096;

/// The most conversations' costs read for one start.
const MOST_COSTS: usize = 64;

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

/// The costs in the outbox at `dir`: each conversation's name and cost, for at most `MOST_COSTS`
/// of them; a name that isn't a conversation's, or a file that isn't a number, is passed over.
pub fn costs(dir: &Path) -> Vec<(String, u64)> {
    let Ok(entries) = std::fs::read_dir(dir.join("cost")) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in entries.flatten().take(MOST_COSTS * 4) {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| conversation(n)) else { continue };
        if let Some(cost) = number(&entry.path()) {
            out.push((name.to_string(), cost));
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
/// and reset. None without a time.
pub fn limits(dir: &Path) -> Option<crate::limits::Reading> {
    let dir = dir.join("limits");
    let at = i64::try_from(number(&dir.join("at"))?).ok()?;
    let mut windows = Vec::new();
    for minutes in WINDOWS {
        let Some(used) = number(&dir.join(format!("{minutes}.used"))) else { continue };
        let resets_at =
            number(&dir.join(format!("{minutes}.resets"))).and_then(|r| i64::try_from(r).ok());
        // At most 100%, as no window is used past it, so a forged number can't show more.
        let used = f64::from(u32::try_from(used.min(10_000)).unwrap_or(10_000)) / 100.0;
        windows.push(crate::limits::Window { minutes, resets_at, used });
    }
    Some(crate::limits::Reading {
        api_ms: number(&dir.join("api_ms")),
        at,
        cli: crate::store::Cli::Claude.label().to_string(),
        windows,
        ..Default::default()
    })
}

/// The conversation a sandboxed session holds now, from its transcripts in its own config folder
/// (`projects`, the per-clone one the jail shows as the CLI's): the most recently written of the
/// files named `<conversation>.jsonl` in its folders, by name and time alone, never read. At most
/// so many folders and files looked at, as the session writes them.
pub fn latest_conversation(projects: &Path) -> Option<String> {
    let mut best: Option<(std::time::SystemTime, String)> = None;
    let folders = std::fs::read_dir(projects).ok()?;
    for folder in folders.flatten().take(MOST_COSTS) {
        if !folder.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(folder.path()) else { continue };
        for file in files.flatten().take(MOST_COSTS * 16) {
            let name = file.file_name();
            let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")) else { continue };
            // Not followed: a link's own time, and only a regular file counts.
            let Ok(meta) = file.metadata() else { continue };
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

/// Clears what a start leaves for the TUI to take as its own: its state, background tasks and
/// costs. The Stop counter stays, as the TUI compares it with what it last saw.
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(dead_code, reason = "sessions are sandboxed on Linux only")
)]
pub fn clear_start(dir: &Path) {
    for name in ["state", "background"] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    let _ = std::fs::remove_dir_all(dir.join("cost"));
}

/// Writes `text` to `path` whole: to a name of this process's own beside it, then renamed over
/// it, so the TUI never reads half of it.
fn write(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp: PathBuf = path.with_extension(format!("{}.tmp", std::process::id()));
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
    write(&dir.join("cost").join(conversation_id), &cost.to_string())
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
    let dir = dir.join("limits");
    for w in &reading.windows {
        if !WINDOWS.contains(&w.minutes) {
            continue;
        }
        let used = hundredths(w.used);
        write(&dir.join(format!("{}.used", w.minutes)), &used.to_string())?;
        match w.resets_at.and_then(|r| u64::try_from(r).ok()) {
            Some(r) => write(&dir.join(format!("{}.resets", w.minutes)), &r.to_string())?,
            None => {
                let _ = std::fs::remove_file(dir.join(format!("{}.resets", w.minutes)));
            }
        }
    }
    match reading.api_ms {
        Some(ms) => write(&dir.join("api_ms"), &ms.to_string())?,
        None => {
            let _ = std::fs::remove_file(dir.join("api_ms"));
        }
    }
    // Last: the TUI reads none of it without the time.
    write(&dir.join("at"), &reading.at.max(0).to_string())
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
        clear_start(&d);
        assert_eq!(read(&d), Said { state: None, stop: Some(2), background: None });
        // Nothing of the writes is left beside them.
        let names: Vec<_> =
            std::fs::read_dir(&d).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, ["stop"]);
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
        std::fs::write(d.join("cost/not-an-id"), "7").unwrap();
        std::fs::write(d.join("cost").join(one.to_uppercase()), "7").unwrap();
        assert_eq!(costs(&d), [(one.to_string(), 1500), (two.to_string(), 20)]);
        assert!(!d.join("escape").exists() && !d.parent().unwrap().join("escape").exists());
        // Many: only so many read.
        for i in 0..200 {
            let id = format!("{i:08x}-0000-4000-8000-000000000000");
            std::fs::write(d.join("cost").join(id), "1").unwrap();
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
        assert_eq!(limits(&d), None, "none noted");
        note_limits(&d, &reading).unwrap();
        let back = limits(&d).unwrap();
        assert_eq!((back.at, back.api_ms), (reading.at, reading.api_ms));
        assert_eq!(back.windows, reading.windows);
        assert_eq!(back.cli, crate::store::Cli::Claude.label());
        // A forged use past 100% shows as 100%.
        std::fs::write(d.join("limits/300.used"), "999999").unwrap();
        assert_eq!(limits(&d).unwrap().windows[0].used, 100.0);
    }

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
        at(&format!("{}.jsonl", one.to_uppercase()), 3_000);
        assert_eq!(latest_conversation(&d).as_deref(), Some(two));
        // A link isn't one, however new.
        std::os::unix::fs::symlink(
            "/etc/passwd",
            d.join("-work-clones-ENG-52")
                .join(format!("{}.jsonl", "b".repeat(8) + "-0000-4000-8000-000000000000")),
        )
        .unwrap();
        assert_eq!(latest_conversation(&d).as_deref(), Some(two));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        /// Any bytes read as a number are digits that print back as themselves.
        #[test]
        fn any_bytes_are_a_number_only_when_digits(bytes in prop::collection::vec(any::<u8>(), 0..24)) {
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
