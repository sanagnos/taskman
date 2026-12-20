//! The one way a sandboxed session's work comes into its project's repository: `run`, on the TUI's
//! worker, for a generation `g` the TUI wanted (`wanted_path`), at a turn's end, a refresh or the
//! close. Under the record's lock (`fetch::Lock`) it settles what a stopped fetch left, re-reads
//! the record as saved, fetches (`fetch::bring`, which re-reads it again before each ref it
//! changes), and publishes what came of it in one file per record (`Published`), only if its `g` is
//! above the one published: an older import never replaces a newer one, so no turn's work is
//! reported lost. While it runs, a file says so (`Importing`); one left by a process that's gone
//! was cut short.
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "the TUI drives it from the next change on; until then, the tests")
)]

use super::fetch::{self, Fetched, Lock, Why};
use super::{Record, Stage};
use crate::jail::Host;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The format of the files here; a reader takes no other.
pub const VERSION: u32 = 1;

/// Where the generation the TUI wants imported for record `id` is kept, in the state folder.
pub fn wanted_path(state: &Path, id: &str) -> PathBuf {
    state.join("clones").join(format!("{id}.wanted"))
}

/// Where record `id`'s outcome is published.
pub fn result_path(state: &Path, id: &str) -> PathBuf {
    state.join("clones").join(format!("{id}.result"))
}

/// Where an import of record `id` under way says so.
pub fn importing_path(state: &Path, id: &str) -> PathBuf {
    state.join("clones").join(format!("{id}.importing"))
}

/// The generation wanted for record `id`: 0 when none has been, None when its file can't be read
/// or isn't one taskman wrote, which no caller may take for none wanted.
pub fn wanted(state: &Path, id: &str) -> Option<u64> {
    match std::fs::read_to_string(wanted_path(state, id)) {
        Ok(t) => t.trim().parse().ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(0),
        Err(_) => None,
    }
}

/// Saves `g` as the generation wanted for record `id`. Only the TUI's thread writes it, so a
/// raise is never lost to another's.
pub fn want(state: &Path, id: &str, g: u64) -> Result<(), String> {
    crate::store::write_durable(&wanted_path(state, id), g.to_string().as_bytes())
        .map_err(|e| format!("couldn't save that its work is wanted: {e}"))
}

/// What an import came to.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Brought in, and the branch followed (or was there).
    Fetched,
    /// Brought in, at the record's `import` ref, and the branch didn't follow: `why`. Or, at the
    /// close only, nothing brought, with no `commit`: the branch is gone from the clone, which no
    /// later try would change, so the close ends kept, saying why (`settled`).
    Kept,
    /// Nothing came across, or not all the way: `why`.
    None,
}

/// A record's outcome, as published: one file, replaced whole, written only under the record's
/// lock and only for a `g` above the one there.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Published {
    pub v: u32,
    pub g: u64,
    /// When, in seconds since the epoch.
    pub at: i64,
    pub state: State,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Where the clone's HEAD was, the session's word for it; None when it couldn't be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<On>,
    /// The branch follows the clone's and no longer has all it had before (`Fetched::dropped`):
    /// `why` says where that is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dropped: bool,
}

/// Where a clone's HEAD was at an import (`fetch::head`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum On {
    /// On this branch, or this ref when it isn't one.
    Branch(String),
    Detached,
}

/// What an import is published as (`settled`).
#[derive(Debug, PartialEq)]
struct Outcome {
    state: State,
    why: String,
    commit: Option<String>,
    on: Option<On>,
    dropped: bool,
}

/// What `outcome`, of an import for `why`, is published as, given where the clone's HEAD was
/// (`on`) and the ticket's `branch`. Only the branch is fetched, so a session that left it says
/// so: what it committed elsewhere isn't fetched. At the close, a branch that's gone ends it Kept,
/// saying why: no later try would bring it back, and nothing is deleted.
fn settled(outcome: &Result<Fetched, String>, branch: &str, on: Option<On>, why: Why) -> Outcome {
    let left = match &on {
        Some(On::Branch(b)) if b != branch => {
            Some(format!("its clone is on {b}, not {branch}: what's committed there isn't fetched"))
        }
        Some(On::Detached) => Some(format!(
            "its clone's HEAD is detached, not on {branch}: what's committed there isn't fetched"
        )),
        _ => None,
    };
    let (state, why, commit) = match outcome {
        Ok(Fetched { commit, kept, dropped }) => {
            let state = if kept.is_some() { State::Kept } else { State::Fetched };
            let whys = [kept.clone(), dropped.clone(), left];
            let why = whys.into_iter().flatten().collect::<Vec<_>>().join("; ");
            (state, why, Some(commit.clone()))
        }
        Err(e) if e.starts_with(fetch::NO_BRANCH) => {
            let gone = match &on {
                Some(On::Branch(b)) if b != branch => format!("{e} any more: it's on {b}"),
                Some(On::Detached) => format!("{e} any more: its HEAD is detached"),
                _ => format!("{e} any more"),
            };
            match why {
                Why::Closing => (
                    State::Kept,
                    format!(
                        "{gone}, so nothing more was fetched; what the session committed stays \
                         in the clone"
                    ),
                    None,
                ),
                _ => (State::None, gone, None),
            }
        }
        Err(e) => {
            let why = [Some(e.clone()), left].into_iter().flatten().collect::<Vec<_>>();
            (State::None, why.join("; "), None)
        }
    };
    let dropped = matches!(outcome, Ok(Fetched { dropped: Some(_), .. }));
    Outcome { state, why, commit, on, dropped }
}

/// An import under way, for `g`, in the process `pid` that started at `started` (clock ticks
/// after boot), so one whose process is gone reads as cut short, even when another took its id.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Importing {
    pub v: u32,
    pub g: u64,
    pub pid: u32,
    pub started: u64,
}

/// Reads one of these files, small and of this format; None when it's not there or isn't.
fn read_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    version: impl Fn(&T) -> u32,
) -> Option<T> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path).ok()?.take(64 << 10).read_to_string(&mut text).ok()?;
    let t: T = serde_json::from_str(&text).ok()?;
    (version(&t) == VERSION).then_some(t)
}

/// Record `id`'s published outcome.
pub fn published(state: &Path, id: &str) -> Option<Published> {
    read_json(&result_path(state, id), |p: &Published| p.v)
}

/// Record `id`'s import under way, or cut short.
pub fn importing(state: &Path, id: &str) -> Option<Importing> {
    read_json(&importing_path(state, id), |i: &Importing| i.v)
}

/// Whether `i` was cut short: its process is gone, or the id is another's now.
pub fn interrupted(i: &Importing) -> bool {
    process_start(i.pid) != Some(i.started)
}

/// Publishes `outcome` for `g`, if `g` is above the generation published: None if it isn't, else
/// what was published. The caller holds the record's lock. One already published for `g` itself
/// (a write before that may not have lasted, which its import tries again) is made to last, and
/// is what `g` came to: the file is left as it is.
fn publish(state: &Path, id: &str, g: u64, outcome: Outcome) -> Result<Option<Published>, String> {
    let failed =
        |e: &dyn std::fmt::Display| format!("couldn't publish what its import came to: {e}");
    match published(state, id) {
        Some(p) if p.g > g => return Ok(None),
        Some(p) if p.g == g => {
            crate::store::make_last(&result_path(state, id)).map_err(|e| failed(&e))?;
            return Ok(Some(p));
        }
        _ => {}
    }
    let Outcome { state: state_now, why, commit, on, dropped } = outcome;
    let at = crate::util::now();
    let p = Published { v: VERSION, g, at, state: state_now, why, commit, on, dropped };
    let bytes = serde_json::to_vec(&p).map_err(|e| e.to_string())?;
    crate::store::write_durable(&result_path(state, id), &bytes).map_err(|e| failed(&e))?;
    Ok(Some(p))
}

/// What `run` came to.
#[derive(Debug, PartialEq)]
pub enum Ran {
    /// Published for its `g`.
    Published(Published),
    /// Its outcome wasn't published: a newer one was, or it couldn't be written (why).
    Unpublished(Result<Fetched, String>, Option<String>),
    /// Nothing was done: the lock couldn't be taken, or the record isn't the one asked about.
    NotRun(String),
}

/// Imports `given`'s branch for generation `g`, within `limit`, and publishes what came of it.
/// The record is read again as saved and must be `given` still, at the stage `why` needs
/// (Closing for the close, Ready otherwise), now and before each ref is changed.
pub fn run(host: &Host, given: &Record, g: u64, why: Why, limit: Duration) -> Ran {
    let until = Instant::now() + limit;
    let id = &given.id;
    // A lock error is an error, not another's import: said, not waited out.
    let _lock = match Lock::take(host, id, until) {
        Ok(lock) => lock,
        Err(why) => return Ran::NotRun(why),
    };
    let current = || -> Result<Record, String> {
        let saved = saved(&host.state, id)?;
        same(&saved, given, why)?;
        Ok(saved)
    };
    let outcome = (|| {
        fetch::settle_record(host, given, until)?;
        let record = current()?;
        let started = process_start(std::process::id()).unwrap_or(0);
        let marker = Importing { v: VERSION, g, pid: std::process::id(), started };
        let bytes = serde_json::to_vec(&marker).map_err(|e| e.to_string())?;
        crate::store::write_durable(&importing_path(&host.state, id), &bytes)
            .map_err(|e| format!("couldn't note that its import began: {e}"))?;
        fetch::bring(host, &record, why, until, &|| current().map(|_| ()))
    })();
    if let Err(e) = &outcome
        && e.starts_with(GONE)
    {
        // Under the lock, so never a running import's: its own, or one cut short, perhaps of the
        // record as it's saved now when `given` was an older copy. Only its note goes with it: the
        // generation is still wanted, so the poll imports again.
        let _ = std::fs::remove_file(importing_path(&host.state, id));
        return Ran::NotRun(e.clone());
    }
    // Read as each import ends, whatever it came to, for what it says (`settled`).
    let on = fetch::head(host, given, until);
    let ran = match publish(&host.state, id, g, settled(&outcome, &given.branch, on, why)) {
        Ok(Some(p)) => Ran::Published(p),
        Ok(None) => Ran::Unpublished(outcome, None),
        Err(e) => Ran::Unpublished(outcome, Some(e)),
    };
    #[cfg(test)]
    fetch::tests::dies_at(fetch::Step::Published);
    let _ = std::fs::remove_file(importing_path(&host.state, id));
    ran
}

/// What starts the reason when the record is gone or another's: nothing is published for it.
const GONE: &str = "its clone's record";

/// Record `id` as saved in `state`'s `tickets.json`, among those taskman uses: another that can't
/// be (`clone::Held`) stops no other's import.
fn saved(state: &Path, id: &str) -> Result<Record, String> {
    #[derive(Deserialize)]
    struct Clones {
        #[serde(default)]
        clones: crate::clone::Records,
    }
    let path = state.join("tickets.json");
    let text = std::fs::read(&path).map_err(|e| format!("couldn't read the saved state: {e}"))?;
    let saved: Clones =
        serde_json::from_slice(&text).map_err(|e| format!("couldn't read the saved state: {e}"))?;
    (saved.clones.ok.into_iter().find(|r| r.id == id))
        .ok_or_else(|| format!("{GONE} is gone; nothing was fetched"))
}

/// Err saying how the record as saved (`saved`) isn't the one asked about (`given`), or isn't at
/// the stage an import for `why` needs.
fn same(saved: &Record, given: &Record, why: Why) -> Result<(), String> {
    let changed = saved.owner.repo != given.owner.repo
        || saved.owner.key != given.owner.key
        || saved.path != given.path
        || saved.real != given.real
        || saved.branch != given.branch
        || saved.default != given.default
        || saved.start != given.start
        || saved.token != given.token
        || saved.identity.map(|i| (i.ino, i.birth)) != given.identity.map(|i| (i.ino, i.birth));
    if changed {
        return Err(format!("{GONE} changed meanwhile; nothing more was done"));
    }
    match (why, saved.stage) {
        (Why::Closing, Stage::Closing) | (Why::Turn | Why::Asked, Stage::Ready) => Ok(()),
        (Why::Closing, _) => Err("its clone isn't being closed now; nothing more was done".into()),
        _ => Err("its clone isn't ready now; nothing more was done".into()),
    }
}

/// When process `pid` started, in clock ticks after boot, from /proc; None when it isn't running.
fn process_start(pid: u32) -> Option<u64> {
    start_in(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// The start time in a process's /proc `stat` line: its 22nd field. Its name, the second, is in
/// brackets and can hold anything, brackets and spaces too: the fields after its last bracket.
fn start_in(stat: &str) -> Option<u64> {
    let (_, after) = stat.rsplit_once(')')?;
    after.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(test)]
mod tests;
