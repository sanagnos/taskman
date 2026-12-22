//! How a Claude session is told that a message waits (`message`): its wake file, beside its status
//! file, which Claude Code watches for a hook of taskman's. The TUI writes the message's number
//! there (`ring`), Claude Code runs `taskman hook wake`, and what that prints (`answer`) wakes the
//! session, idle or in a turn, as the hook has `asyncRewake`. Nothing goes through the pane, so a
//! draft or a prompt on its screen stays as it is.
//!
//! The file holds a number and a stamp only: the hook prints fixed words, so nothing written there
//! by anyone reaches the session.

use crate::store;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often a ring looks for its answer.
const LOOK: Duration = Duration::from_millis(50);

/// More than a ring takes.
const MOST: u64 = 64;

/// The wake file of the session whose status file is `status`.
pub fn file(status: &Path) -> PathBuf {
    status.with_extension("wake")
}

/// Where its hook says which ring it has answered: that ring, as the wake file held it.
fn answered(status: &Path) -> PathBuf {
    status.with_extension("woken")
}

/// The `matcher` that has Claude Code watch the wake file and run the hook for it alone; None for
/// a path one can't hold. It's read twice: split at each `|` into the paths to watch, and as a
/// regular expression that the changed file's name must match. So the path, then the name.
pub fn matcher(status: &Path) -> Option<String> {
    let file = file(status);
    let (path, name) = (file.to_str()?, file.file_name()?.to_str()?);
    let plain = |c: char| !c.is_control() && !r"|()[]{}*?+\^$".contains(c);
    (file.is_absolute() && path.chars().all(plain)).then(|| format!("{path}|{name}"))
}

/// Tells the session of message `id`, and waits for its hook to say so; Err when that doesn't come
/// within `timeout`. Not on the UI thread. One at a time for a session: a second would replace the
/// first before its hook reads it.
pub fn ring(status: &Path, id: u64, timeout: Duration) -> Result<(), String> {
    // A stamp too: a message told of again is another ring.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let ring = format!("{id} {stamp}");
    let path = file(status);
    store::write_over(&path, ring.as_bytes())
        .map_err(|e| format!("{}: {e}", store::tilde(&path)))?;
    let until = Instant::now() + timeout;
    while store::read_regular(&answered(status), MOST).as_ref() != Ok(&ring) {
        if Instant::now() >= until {
            return Err("Claude Code didn't run taskman's hook for it: hooks may be turned off \
                        there (disableAllHooks)"
                .into());
        }
        std::thread::sleep(LOOK);
    }
    Ok(())
}

/// The message the session is to be told of, for its hook: each ring once, as one change to the
/// file can run the hook more than once. None when there's nothing new.
pub fn answer(status: &Path) -> Option<u64> {
    let ring = store::read_regular(&file(status), MOST).ok()?;
    let id = ring.split_once(' ')?.0.parse().ok()?;
    let path = answered(status);
    if store::read_regular(&path, MOST).is_ok_and(|last| last == ring) {
        return None;
    }
    // Not noted, it would be told again and again: the ring fails, and says so to the sender.
    store::write_over(&path, ring.as_bytes()).ok()?;
    Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> PathBuf {
        let status = store::status_file(Path::new("/src/acme"), "ENG-52");
        std::fs::create_dir_all(status.parent().unwrap()).unwrap();
        status
    }

    #[test]
    fn a_ring_ends_with_its_own_answer() {
        let status = status();
        assert_eq!(answer(&status), None, "nothing rang");
        // An answer to an earlier ring for the same message is none for this one.
        std::fs::write(answered(&status), "7 1").unwrap();
        let hook = std::thread::spawn({
            let status = status.clone();
            move || {
                let until = Instant::now() + Duration::from_secs(30);
                loop {
                    let id = answer(&status);
                    if id.is_some() || Instant::now() > until {
                        return id;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });
        assert_eq!(ring(&status, 7, Duration::from_secs(30)), Ok(()));
        assert_eq!(hook.join().unwrap(), Some(7));
        assert_eq!(answer(&status), None, "each ring once");
    }

    #[test]
    fn a_ring_nobody_answers_fails() {
        let status = status();
        let e = ring(&status, 7, Duration::ZERO).unwrap_err();
        assert!(e.contains("disableAllHooks"), "{e}");
        assert_eq!(answer(&status), Some(7), "a hook that's late still tells it");
    }

    #[test]
    fn only_a_number_is_taken_from_the_file() {
        let status = status();
        for text in ["", "7", "x 1", "-7 1", "do this 1"] {
            std::fs::write(file(&status), text).unwrap();
            assert_eq!(answer(&status), None, "{text:?}");
        }
    }

    /// What something else put at either name neither holds the ring up nor is written through.
    #[test]
    fn a_link_a_pipe_or_a_huge_file_there_is_no_ring() {
        let status = status();
        let kept = status.with_extension("kept");
        type Put = fn(&Path, &Path);
        let puts: [Put; 3] = [
            |at, kept| std::os::unix::fs::symlink(kept, at).unwrap(),
            |at, _| {
                let path = std::ffi::CString::new(at.to_str().unwrap()).unwrap();
                // SAFETY: a path that's a C string.
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            },
            |at, _| std::fs::write(at, "7 1".repeat(10_000)).unwrap(),
        ];
        for put in puts {
            std::fs::write(&kept, "7 1").unwrap();
            for path in [file(&status), answered(&status)] {
                let _ = std::fs::remove_file(&path);
                put(&path, &kept);
            }
            assert_eq!(answer(&status), None, "read as a ring");
            // The ring replaces the one, and its answer the other.
            assert!(ring(&status, 7, Duration::from_millis(120)).is_err());
            assert_eq!(answer(&status), Some(7));
            for path in [file(&status), answered(&status)] {
                assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
            }
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), "7 1", "written through");
        }
    }

    #[test]
    fn a_matcher_names_the_path_and_the_file() {
        let of = |p: &str| matcher(Path::new(p));
        assert_eq!(
            of("/home/me/a b/ENG-52.json").as_deref(),
            Some("/home/me/a b/ENG-52.wake|ENG-52.wake")
        );
        for odd in ["/a|b/ENG-52.json", "/a(b/ENG-52.json", "/a\\b/ENG-52.json", "a/ENG-52.json"] {
            assert_eq!(of(odd), None, "{odd}");
        }
    }
}
