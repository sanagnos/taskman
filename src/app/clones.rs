//! Sandboxed sessions' clones in the TUI: making one for a ticket (`create_clone`), what closing
//! the ticket does to its record (`close_clone`), and what's done with each record at start
//! (`recover_clones`). Only this thread changes a record, and each change is saved before the step
//! it allows. Workers report back as `Msg::Clone` with the record's id and the creation's
//! (`clone_creations`), and a reply whose record is gone, or isn't the creation's, is dropped.

use super::sync::Sender;
use super::toasts::Level;
use super::{App, Fetch, Id, Msg, TicketView};
use crate::clone::{self, Action, At, Found, Record, Seen, Stage, folder, make};
use crate::jail::Host;
use crate::store;
use crate::tracker::{Access, FetchError, Text};
use crate::worktree;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long looking at one record's folder at start may take (`clone::observe`).
const OBSERVE_LIMIT: Duration = Duration::from_secs(10);
/// How long one of recovery's steps may take before it's said that its record is left alone
/// until it finishes: a deletion can take minutes, within its own limit (`folder::delete`).
const STEP_LIMIT: Duration = Duration::from_secs(30);
/// How long a fetch a refresh asks for may take.
const FETCH_LIMIT: Duration = clone::fetch::FETCH_LIMIT;

/// What a clone's worker found or did, for the UI thread to save or apply.
pub(in crate::app) enum Reply {
    /// The record to save as Cloning, for the ticket `id` of creation `n`: reserved and checked,
    /// with where it starts (`start`), whether its branch tracks origin's, and what to say of
    /// where it starts; or why not.
    Reserved { n: u64, id: Id, made: Result<Box<Reserved>, String> },
    /// A change to save before the worker goes on, which waits for `ack`: true to go on.
    Save { n: u64, record: String, change: Change, ack: mpsc::Sender<bool> },
    /// The clone is built, with what to say of it, or the attempt failed.
    Built { n: u64, record: String, res: Result<Option<String>, Failed> },
    /// A record's folder looked at: at start (`start`), or as its ticket closed.
    Seen { record: String, seen: Seen, start: bool },
    /// A step recovery asked for finished.
    Recovered { record: String, step: Step, res: Result<Option<String>, String> },
    /// A step recovery asked for hasn't finished in `STEP_LIMIT`: the record is said to be left
    /// alone until it does, when `Recovered` follows.
    Stalled { record: String, why: String },
    /// An import for generation `g` ended (`import_wanted`).
    Imported { record: String, g: u64, ran: clone::import::Ran },
}

/// Where a record's imports stand, as the TUI sees them (`clone::import`).
#[derive(Default)]
pub(in crate::app) struct Imports {
    /// The generation wanted, as saved: the TUI's thread is its one writer, so what's here is the
    /// file's, read once.
    pub(in crate::app) wanted: u64,
    /// The generation published, as last read.
    pub(in crate::app) published: u64,
    /// The highest generation an import of this process's was started for: one isn't started
    /// again for it but as `retry` says.
    pub(in crate::app) tried: u64,
    /// An import that came to nothing lasting (its lock not taken, the record changed, its
    /// outcome not written or not synced), tried again for the same generation once its wait is
    /// up, while it's wanted and none is under way. Until then a result on disk for it isn't
    /// counted as published: its write may not last.
    pub(in crate::app) retry: Option<Retry>,
    /// The generation a refresh asked for, until an import for it or a later one ends: that one's
    /// outcome is said whatever it is.
    asked: u64,
    /// The outcome's and the marker's files' times and sizes as last read: read again only when
    /// one changes, or a turn ends.
    pub(in crate::app) stamps: Option<[Option<(std::time::SystemTime, u64)>; 2]>,
    /// An import of this record's was cut short (its marker's process gone) and runs again.
    interrupted: bool,
    /// Its close, once its record is Closing.
    pub(in crate::app) close: Option<Close>,
    /// What's said of it once it's kept, when its folder has been closed off (or couldn't be).
    kept_said: Option<String>,
}

/// A close's final import (a close keeps the clone, and fetches its work last): for a
/// generation of its own, begun once the record is Closing and its session reaped, and how its
/// tries went. An import already under way when it began counts for nothing here.
#[derive(Default)]
pub(in crate::app) struct Close {
    /// The generation it imports for: 0 until it's begun this run.
    pub(in crate::app) g: u64,
    /// Its generation is used up (an outcome that brought nothing was published for it): the next
    /// try takes another.
    fresh: bool,
    tries: u32,
    /// Not tried again before this.
    pub(in crate::app) next: Option<Instant>,
    /// Why its last try came to nothing.
    pub(in crate::app) why: Option<String>,
    /// Its last try didn't bring its work: it's still only in the clone.
    unfetched: bool,
}

/// An import for generation `g` that came to nothing lasting: tried again at `next`.
pub(in crate::app) struct Retry {
    pub(in crate::app) g: u64,
    tries: u32,
    pub(in crate::app) next: Instant,
    /// What its note says: what came across, and why.
    note: (Fetch, String),
}

/// How often kept records' folders are looked at again (`look_at_kept`).
pub(in crate::app) const KEPT_LOOK: Duration = Duration::from_secs(60);

/// The first wait before an import that came to nothing lasting is tried again.
pub(in crate::app) const RETRY_FIRST: Duration = Duration::from_secs(5);
/// The longest wait between tries: a fault that lasts is tried no more often than this.
pub(in crate::app) const RETRY_MOST: Duration = Duration::from_secs(300);

/// The wait before try `tries` + 1 of an import, the first after `first`: twice the last's,
/// up to `RETRY_MOST`.
pub(in crate::app) fn retry_wait(first: Duration, tries: u32) -> Duration {
    first.saturating_mul(1 << tries.saturating_sub(1).min(16)).min(RETRY_MOST)
}

/// What a ticket's note says of an import's outcome `p` (`TicketView::fetch_note`): none when its
/// branch came across and followed, and the session was on it.
fn note_of(p: &clone::import::Published) -> Option<(Fetch, String)> {
    use clone::import::State;
    let why = crate::untrusted::line(&p.why);
    match p.state {
        State::Fetched if p.why.is_empty() => None,
        State::Fetched if p.dropped => Some((Fetch::Dropped, why)),
        State::Fetched => Some((Fetch::OffBranch, why)),
        State::Kept => Some((Fetch::Kept, why)),
        State::None => Some((Fetch::NotFetched, why)),
    }
}

/// Whether record `r`'s last work may be only in its clone, for deleting its project: Closing
/// with a close that hasn't fetched it (`close`: whether its last try brought nothing, None before
/// any); or Kept without its last published outcome proving it was (fetched, or kept at
/// `import` with a commit), such as one whose close found its branch gone (`import::settled`), or
/// one recovery kept, or whose outcome can't be read.
fn work_unfetched(r: &Record, close: Option<bool>) -> bool {
    use clone::import::State;
    match r.stage {
        Stage::Closing => close.is_none_or(|unfetched| unfetched),
        Stage::Kept => !clone::import::published(&store::state_dir(), &r.id).is_some_and(|p| {
            p.state == State::Fetched || (p.state == State::Kept && p.commit.is_some())
        }),
        _ => false,
    }
}

/// What a toast says of ticket `name`'s import's `note` (`TicketView::fetch_note`).
fn fetch_toast(name: &str, (fetch, why): &(Fetch, String)) -> String {
    match fetch {
        Fetch::NotFetched => format!("{name}'s branch wasn't fetched: {why}"),
        Fetch::Kept | Fetch::Dropped | Fetch::OffBranch => format!("{name}: {why}"),
    }
}

/// How to look inside a kept clone, or delete it, without running what the session left in it:
/// a shell prompt that shows git, or an editor, runs git there, with the session's settings for
/// it, just by entering or opening it. `sealed` when it's closed off.
pub(in crate::app) fn kept_how(sealed: bool) -> String {
    let look = "use ls, cp or diff from outside it, as a prompt that shows git, or an editor, runs \
                git there with the session's settings just by entering or opening it; to delete \
                it, chmod -R u+rwx it, then rm -rf it";
    match sealed {
        true => format!("It's closed off: to look inside, chmod u+rwx it, then {look}"),
        false => format!("To look inside, {look}"),
    }
}

/// What's said of a close's try whose work didn't come across, for `why`.
fn unfetched(why: &str) -> String {
    format!("its last work wasn't fetched: {}", crate::untrusted::line(why))
}

/// What's said of ticket `key`'s clone at `path`, forgotten with its project: whether its last
/// work wasn't fetched (`unfetched`), and whether it was closed off (`shut`).
fn forgotten(key: &str, path: &str, unfetched: bool, shut: Result<(), String>) -> String {
    let lost = if unfetched {
        format!("{key}'s last work wasn't fetched; its")
    } else {
        format!("{key}'s")
    };
    match shut {
        Ok(()) => format!("{lost} clone stays at {path}, closed off"),
        Err(why) => format!("{lost} clone stays at {path}, open: {why}"),
    }
}

/// The note while an import cut short runs again.
const CUT_SHORT: &str = "an import was cut short; it runs again";

pub(in crate::app) struct Reserved {
    record: Record,
    track: bool,
    note: Option<String>,
    /// The projects whose repository is the record's, by its common folder: its own, and any
    /// other checkout of it (a linked worktree added as a project), whose branches are the same.
    same_repo: Vec<PathBuf>,
    /// The repository's common folder, resolved: to tell the checkouts of creations in flight
    /// together, which `same_repo` didn't see.
    common: Option<PathBuf>,
}

/// What a creation's worker asks to have saved (`Reply::Save`).
pub(in crate::app) enum Change {
    /// The branch was there already, at this commit, which the clone starts at.
    Start(String),
    /// The folder is made: its identity.
    Identity(clone::Identity),
}

/// Why an attempt at a clone failed, and what of what it made was taken away again: the record
/// keeps what wasn't (its identity, its `start`), for a retry, a close or recovery to take away.
pub(in crate::app) struct Failed {
    why: String,
    folder_gone: bool,
    branch_undone: bool,
}

impl Failed {
    /// Failed before it made anything.
    fn nothing(why: String) -> Failed {
        Failed { why, folder_gone: true, branch_undone: true }
    }
}

/// A step recovery runs on a worker (`Reply::Recovered`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Step {
    /// Take the folder away, only if it holds just what taskman put there first
    /// (`folder::clear`), and undo the branch, then drop the record or make it again.
    Clear { then_drop: bool },
    /// Undo the branch, then drop the record.
    Drop,
    /// Finish removing the folder at its removal name, then drop the record.
    Finish,
    /// Close off the folder at `at`.
    Seal(At),
}

/// The ticket that owns record `id`: one pointing at it by id.
fn owner_of(tickets: &[TicketView], r: &Record) -> Option<usize> {
    tickets.iter().position(|tv| {
        tv.t.clone_id.as_deref() == Some(&r.id) && tv.t.is(&r.owner.repo, &r.owner.key)
    })
}

impl App {
    pub(in crate::app) fn record(&self, id: &str) -> Option<usize> {
        self.clones.iter().position(|r| r.id == id)
    }

    /// Why ticket `t`'s clone is left alone, if its record is one taskman can't use
    /// (`clone::Held`).
    pub(in crate::app) fn held_why(&self, t: &store::Ticket) -> Option<String> {
        let held = clone::held(&self.held, t.clone_id.as_deref()?)?;
        Some(format!(
            "its clone's record in tickets.json can't be used ({}): taskman leaves it and its \
             clone alone until the record is fixed",
            held.why
        ))
    }

    /// Says, as taskman starts, which records it can't use and leaves alone.
    fn say_held(&mut self) {
        let said: Vec<String> = (self.held.iter())
            .map(|h| {
                let key = crate::untrusted::line(&h.guard.owner.key);
                format!(
                    "{key}: its sandboxed clone's record in tickets.json can't be used ({}): \
                     it's kept as it is, and its clone left alone until the record is fixed",
                    h.why
                )
            })
            .collect();
        for line in said {
            self.warn(line);
        }
    }

    /// Makes the sandboxed ticket `i`'s clone in the background, as `create_worktree` makes a
    /// worktree: its session waits for it. A ticket whose record is Reserved (an attempt that
    /// failed) makes it again with that record's branch and path; one whose record is anything
    /// else isn't made again, and says why.
    pub(in crate::app) fn create_clone(&mut self, p: usize, i: usize) {
        let retry = match self.tickets[i].t.clone_id.as_deref().map(|id| self.record(id)) {
            None => None,
            Some(None) => {
                if let Some(why) = self.held_why(&self.tickets[i].t) {
                    return self.clone_refused(i, &why);
                }
                return self
                    .clone_refused(i, "its clone's record is gone; close it and add it again");
            }
            // Made, or not, once it's looked at; one left alone says so again, as Enter cleared it.
            Some(Some(r)) if self.recovering.contains_key(&self.clones[r].id) => {
                let Some(Some(why)) = self.recovering.get(&self.clones[r].id) else { return };
                let why = format!("it's left alone {why}");
                return self.clone_refused(i, &why);
            }
            Some(Some(r)) if self.clones[r].stage == Stage::Reserved => {
                Some(self.clones[r].clone())
            }
            Some(Some(r)) => {
                let why = format!(
                    "its clone is {:?} from an earlier run; restart taskman to look at it again",
                    self.clones[r].stage
                );
                return self.clone_refused(i, &why.to_lowercase());
            }
        };
        if self.projects[p].worktrees.inside {
            return self.clone_refused(
                i,
                "a sandboxed ticket's clone can't go inside the main checkout; set Folder to \
                 beside it in Project settings",
            );
        }
        let access = self.access(&self.tickets[i].t);
        let later = match access {
            Access::Reading => self.trackers.access_later(&self.config, &self.projects[p]),
            _ => None,
        };
        self.creations += 1;
        let n = self.creations;
        self.fetches += 1;
        let fetch = self.fetches;
        let records = self.guards();
        let writable = crate::sandbox::WriteList::new(&records);
        let projects: Vec<PathBuf> = self.projects.iter().map(|p| p.repo.clone()).collect();
        // Worktrees, and those being made, whose folders aren't the guard's to know yet: other
        // tickets', as this one's pending folder is where its clone goes (`prefix S`).
        let worktrees: Vec<PathBuf> = (self.tickets.iter().enumerate())
            .filter(|&(j, tv)| j != i && tv.t.clone_id.is_none())
            .map(|(_, tv)| tv)
            .flat_map(|tv| {
                let made = (tv.t.cwd != tv.t.repo).then(|| tv.t.cwd.clone());
                let pending = tv.t.pending_worktree.as_ref().and_then(|w| w.folder.clone());
                made.into_iter().chain(pending)
            })
            .collect();
        let prefs = &self.projects[p].worktrees;
        let provider = self.projects[p].tracker.as_ref().map(|t| t.provider);
        let format = prefs.branch_format().to_string();
        let tv = &mut self.tickets[i];
        tv.creating = true;
        tv.creation_id = n;
        let (key, repo, tx) = (tv.t.key.clone(), tv.t.repo.clone(), self.tx.clone());
        let pending = tv.t.pending_worktree.get_or_insert_default();
        let folder = (pending.folder.clone())
            .unwrap_or_else(|| worktree::folder_path(worktree::BESIDE, &repo, &key));
        let fixed_branch = retry.as_ref().map(|r| r.branch.clone()).or(pending.branch.clone());
        let adopt = pending.adopt && pending.branch.is_some();
        let set_ref = pending.set_ref.clone();
        let base = pending.base.clone();
        // Its spinner only for a fetch that runs: none with the branch known already.
        let started = match &access {
            Access::Client(c) if c.remote() && fixed_branch.is_none() => {
                tv.jira.start(fetch);
                true
            }
            _ => false,
        };
        let report = self.reporter();
        let thread = std::thread::spawn(store::job(move || {
            let mut fetched = false;
            let res = report.caught(|| {
                let issue = match (fixed_branch.is_none(), later.map_or(access, |f| f())) {
                    (true, Access::Client(client)) => Some(
                        report
                            .reported(&format!("fetching {key}"), || {
                                client.fetch(&key, Text::Plain)
                            })
                            .and_then(|r| r.map_err(FetchError::repeated)),
                    ),
                    _ => None,
                };
                let (title, tracker_branch) = match &issue {
                    Some(Ok(i)) => (i.summary.clone(), i.branch.clone()),
                    _ => Default::default(),
                };
                if let Some(res) = issue
                    && started
                {
                    let _ = tx.send(Msg::Jira(fetch, (repo.clone(), key.clone()), res));
                    fetched = true;
                }
                let branch = fixed_branch.unwrap_or_else(|| {
                    worktree::branch_name(&format, provider, &key, &title, &tracker_branch)
                });
                let owner = clone::Owner {
                    repo: repo.clone(),
                    key: key.clone(),
                    extra: Default::default(),
                };
                // Before anything's made for it.
                if let Ok(common) = crate::git::common_folder(&repo) {
                    make::not_shallow(&common)?;
                }
                let default = worktree::default_branch_name(&repo);
                let mut record = match retry {
                    Some(r) => {
                        leftovers(&r, &writable.look())?;
                        // The user may have moved the branch since the last try.
                        let adopted = r.adopted
                            && worktree::still_ours(&repo, &r.branch, set_ref.as_deref(), true);
                        Record { token: fresh_token()?, identity: None, start: None, adopted, ..r }
                    }
                    None => Record {
                        adopted: worktree::still_ours(&repo, &branch, set_ref.as_deref(), adopt),
                        ..Record::reserve(owner, &folder, &branch, &default)?
                    },
                };
                let common = |p: &std::path::Path| {
                    crate::git::common_folder(p).ok().and_then(|c| std::fs::canonicalize(c).ok())
                };
                let mine = common(&repo);
                let mut same_repo = vec![repo.clone()];
                for r in &records {
                    let theirs = &r.owner.repo;
                    if !same_repo.contains(theirs) && mine.is_some() && common(theirs) == mine {
                        same_repo.push(theirs.clone());
                    }
                }
                let others: Vec<Record> =
                    records.into_iter().filter(|r| r.id != record.id).collect();
                let drives = crate::sandbox::drives()?;
                clone::check_path(
                    &record.path,
                    &record.real,
                    &others,
                    &projects,
                    &worktrees,
                    &drives,
                )?;
                let base = base.as_ref().map(|b| b.branch.as_str());
                let starting = worktree::starting_commit(&repo, &record.branch, base)?;
                record.start = Some(starting.commit);
                let (track, note) = (starting.track, starting.note);
                Ok(Box::new(Reserved { record, track, note, same_repo, common: mine }))
            });
            // A panic before the fetch replied would leave its spinner on.
            if let Err(e) = &res
                && started
                && !fetched
            {
                let _ = tx.send(Msg::Jira(fetch, (repo.clone(), key.clone()), Err(e.clone())));
            }
            let made = res.and_then(|r| r);
            let _ = tx.send(Msg::Clone(Reply::Reserved { n, id: (repo, key), made }));
        }));
        self.tickets[i].creation = Some(thread);
        self.save();
    }

    /// Says why ticket `i`'s clone isn't made, and leaves it waiting until Enter.
    fn clone_refused(&mut self, i: usize, why: &str) {
        let key = self.qualified(&self.tickets[i].t);
        let pending = self.tickets[i].t.pending_worktree.get_or_insert_default();
        if pending.error.as_deref() != Some(why) {
            pending.error = Some(why.to_string());
            self.error(format!("Couldn't make {key}'s clone: {why}"));
            self.save();
        }
    }

    /// Applies what a clone's worker sent.
    pub(in crate::app) fn on_clone(&mut self, reply: Reply) {
        match reply {
            Reply::Reserved { n, id, made } => self.reserved(n, &id, made),
            Reply::Save { n, record, change, ack } => {
                let go = self.save_step(n, &record, change);
                let _ = ack.send(go);
            }
            Reply::Built { n, record, res } => self.built(n, &record, res),
            Reply::Seen { record, seen, start } => self.seen(&record, &seen, start),
            Reply::Recovered { record, step, res } => self.recovered(&record, step, res),
            Reply::Imported { record, g, ran } => self.imported(&record, g, ran),
            Reply::Stalled { record, why } => {
                if let Some(r) = self.record(&record) {
                    let key = self.clones[r].owner.key.clone();
                    let why = format!("until its step finishes: {why}");
                    self.warn(format!("{key}'s clone is left alone {why}"));
                    self.recovering.insert(record, Some(why));
                }
            }
        }
        // An import ended, a clone was recovered or became ready: what's wanted may start now,
        // and a close go on.
        for i in 0..self.tickets.len() {
            self.import_wanted(i);
        }
        self.advance_closes();
    }

    /// The creation `n`'s ticket, while it's still creating that one.
    fn creating(&self, n: u64) -> Option<usize> {
        self.tickets.iter().position(|tv| tv.creating && tv.creation_id == n)
    }

    /// A record reserved for ticket `id`: saved as Cloning, with the ticket pointing at it, and
    /// its worker started; or, when it can't be (another record took its path or branch
    /// meanwhile, a save that failed), the ticket says why.
    fn reserved(&mut self, n: u64, _id: &Id, made: Result<Box<Reserved>, String>) {
        // Its ticket closed meanwhile: nothing was made, nor saved.
        self.closed_creating.remove(&n);
        let Some(i) = self.creating(n) else { return };
        let fail = |app: &mut App, why: String| {
            let key = app.qualified(&app.tickets[i].t);
            let tv = &mut app.tickets[i];
            (tv.creating, tv.creation) = (false, None);
            tv.t.pending_worktree.get_or_insert_default().error = Some(why.clone());
            app.error(format!("Couldn't make {key}'s clone: {why}"));
            app.save();
        };
        let Reserved { mut record, track, note, mut same_repo, common } = match made {
            Ok(r) => *r,
            Err(why) => return fail(self, why),
        };
        if let Some(common) = common {
            same_repo.extend(
                (self.commons.iter()).filter(|(_, c)| **c == common).map(|(p, _)| p.clone()),
            );
            self.commons.insert(record.owner.repo.clone(), common);
        }
        let guards = self.guards();
        let taken = guards.iter().filter(|r| r.id != record.id).find(|r| {
            r.holds(&record.path)
                || r.holds(&record.real)
                || record.holds(&r.path)
                || record.holds(&r.real)
                // A kept clone's is shared: it never fetches again (`prefix S` back to a clone).
                || (same_repo.contains(&r.owner.repo)
                    && r.branch == record.branch
                    && r.stage != Stage::Kept)
        });
        if let Some(r) = taken {
            let why = format!(
                "another sandboxed ticket's clone ({}) has its folder or branch",
                crate::untrusted::line(&r.owner.key)
            );
            return fail(self, why);
        }
        record.stage = Stage::Cloning;
        let before = self.clones.clone();
        match self.record(&record.id) {
            Some(r) => self.clones[r] = record.clone(),
            None => self.clones.push(record.clone()),
        }
        let old_id = self.tickets[i].t.clone_id.replace(record.id.clone());
        if let Err(why) = self.try_save() {
            self.clones = before;
            self.tickets[i].t.clone_id = old_id;
            return fail(self, why);
        }
        if let Some(note) = note {
            self.warn(format!("{}: {note}", self.qualified(&self.tickets[i].t)));
        }
        self.clone_creations.insert(record.id.clone(), n);
        let guards = self.guards();
        let writable = crate::sandbox::WriteList::new(&guards);
        let others: Vec<Record> = guards.into_iter().filter(|r| r.id != record.id).collect();
        let projects: Vec<PathBuf> = self.projects.iter().map(|p| p.repo.clone()).collect();
        let (tx, report) = (self.tx.clone(), self.reporter());
        let thread = std::thread::spawn(store::job(move || {
            let id = record.id.clone();
            let res = report
                .caught(|| build(&tx, n, record, track, &writable.look(), &others, &projects))
                .unwrap_or_else(|why| {
                    Err(Failed { why, folder_gone: false, branch_undone: false })
                });
            let _ = tx.send(Msg::Clone(Reply::Built { n, record: id, res }));
        }));
        self.tickets[i].creation = Some(thread);
    }

    /// Saves a change creation `n`'s worker asked for: true to go on. Saved for a record whose
    /// ticket closed meanwhile (Abandoned) too, so recovery knows what was made, but that one
    /// stops.
    fn save_step(&mut self, n: u64, id: &str, change: Change) -> bool {
        if self.clone_creations.get(id) != Some(&n) {
            return false;
        }
        let Some(r) = self.record(id) else { return false };
        let before = self.clones[r].clone();
        match change {
            Change::Start(start) => self.clones[r].start = Some(start),
            Change::Identity(identity) => self.clones[r].identity = Some(identity),
        }
        if self.try_save().is_err() {
            self.clones[r] = before;
            return false;
        }
        self.clones[r].stage == Stage::Cloning
    }

    /// Creation `n` of record `id` finished: Ready, and its ticket works there; or back to
    /// Reserved, saying why. A record whose ticket closed meanwhile goes to Closing when it's
    /// built, and is dropped when what was made is all gone.
    fn built(&mut self, n: u64, id: &str, res: Result<Option<String>, Failed>) {
        self.closed_creating.remove(&n);
        if self.clone_creations.get(id) != Some(&n) {
            return;
        }
        self.clone_creations.remove(id);
        let Some(r) = self.record(id) else { return };
        let owner = owner_of(&self.tickets, &self.clones[r]);
        if let Some(i) = owner {
            let tv = &mut self.tickets[i];
            (tv.creating, tv.creation) = (false, None);
        }
        let abandoned = self.clones[r].stage == Stage::Abandoned;
        let key = self.clones[r].owner.key.clone();
        let before = self.clones[r].clone();
        match res {
            Ok(_) if abandoned => self.clones[r].stage = Stage::Closing,
            Ok(note) => return self.ready(r, owner, note),
            Err(Failed { why, folder_gone, branch_undone }) if abandoned => {
                if folder_gone && branch_undone {
                    self.clones.remove(r);
                } else {
                    self.warn(format!(
                        "{key}'s clone stopped part-way after it closed ({why}); taskman tries \
                         again at its next start"
                    ));
                }
            }
            Err(Failed { why, folder_gone, branch_undone }) => {
                let record = &mut self.clones[r];
                record.stage = Stage::Reserved;
                if folder_gone {
                    record.identity = None;
                }
                if branch_undone {
                    record.start = None;
                }
                if let Some(i) = owner {
                    let key = self.qualified(&self.tickets[i].t);
                    let pending = self.tickets[i].t.pending_worktree.get_or_insert_default();
                    pending.error = Some(why.clone());
                    self.error(format!("Couldn't make {key}'s clone: {why}"));
                }
            }
        }
        // Not saved: the record stays as the file has it, which the next start looks at again.
        if let Err(e) = self.try_save() {
            match self.record(id) {
                Some(r) => self.clones[r] = before,
                None => self.clones.insert(r.min(self.clones.len()), before),
            }
            let why = format!("this run: couldn't save it: {e}");
            self.warn(format!("{key}'s clone is left alone {why}"));
            self.recovering.insert(id.to_string(), Some(why));
        }
    }

    /// Record `r`'s clone is built: Ready, and its ticket `owner` works there, once that's saved.
    /// When it can't be, nothing changes in memory either: the record stays Cloning, which the
    /// next start's recovery deletes and makes again, and the ticket says so.
    fn ready(&mut self, r: usize, owner: Option<usize>, note: Option<String>) {
        let before = (self.clones[r].clone(), owner.map(|i| self.tickets[i].t.clone()));
        // From now on its session can commit to its branch.
        let worked = store::Worked::of(&self.clones[r]);
        let new = !self.worked.contains(&worked);
        if new {
            self.worked.push(worked);
        }
        let record = &mut self.clones[r];
        record.stage = Stage::Ready;
        let (path, branch) = (record.path.clone(), record.branch.clone());
        // Where its last clone's commits are, when that clone's final fetch left them off the
        // branch.
        let left = owner.and_then(|i| self.tickets[i].t.pending_worktree.as_ref()?.left.clone());
        if let Some(i) = owner {
            let t = &mut self.tickets[i].t;
            (t.cwd, t.branch) = (path.clone(), Some(branch.clone()));
            (t.pending_worktree, t.created_worktree) = (None, false);
        }
        if let Err(e) = self.try_save() {
            self.clones[r] = before.0;
            if new {
                self.worked.pop();
            }
            let key = self.clones[r].owner.key.clone();
            let why = format!("it's made, but {e}; taskman makes it again at its next start");
            if let (Some(i), Some(t)) = (owner, before.1) {
                self.tickets[i].t = t;
                let pending = self.tickets[i].t.pending_worktree.get_or_insert_default();
                pending.error = Some(why.clone());
            }
            let left = format!("this run: {why}");
            self.recovering.insert(self.clones[r].id.clone(), Some(left));
            return self.error(format!("Couldn't make {key}'s clone: {why}"));
        }
        if let Some(i) = owner {
            let key = self.qualified(&self.tickets[i].t);
            let note = note.into_iter().chain(left).map(|n| format!("; {n}")).collect::<String>();
            let msg = format!(
                "{key} works in its sandboxed clone {} on {branch}{note}",
                store::tilde(&path)
            );
            if note.is_empty() { self.toast(msg) } else { self.warn(msg) }
        }
    }

    /// Why ticket `i` can't close now, if so: its clone's record is still being looked at, from
    /// start, or is left alone (this run, or until a step finishes).
    pub(in crate::app) fn clone_busy(&self, i: usize) -> Option<String> {
        let t = &self.tickets.get(i)?.t;
        if let Some(why) = self.held_why(t) {
            return Some(format!("{} {why}", t.display()));
        }
        let why = self.recovering.get(t.clone_id.as_ref()?)?;
        Some(match why {
            None => {
                format!("{}'s clone is still being looked at; try again in a moment", t.display())
            }
            Some(why) => format!("{}'s clone is left alone {why}", t.display()),
        })
    }

    /// Whether a clone of ticket `t`'s, closed, is still on its last fetch: its work isn't on its
    /// branch yet.
    pub(crate) fn clone_closing(&self, t: &store::Ticket) -> bool {
        self.closing_clones(t).next().is_some()
    }

    /// Why that fetch hasn't worked yet, once a try of it came to nothing.
    pub(crate) fn clone_closing_why(&self, t: &store::Ticket) -> Option<&str> {
        self.closing_clones(t).find_map(|r| self.close_why(&r.id))
    }

    fn closing_clones<'a>(&'a self, t: &'a store::Ticket) -> impl Iterator<Item = &'a Record> {
        (self.clones.iter())
            .filter(|r| r.stage == Stage::Closing && r.owner.repo == t.repo && r.owner.key == t.key)
    }

    /// What closing ticket `t` does to its clone's record, in the same save as the close: a
    /// Reserved one is dropped, one being made is Abandoned (its worker stops at its next step
    /// and takes away what it made), and a Ready one goes to Closing. A Reserved one an attempt
    /// left something of (its folder, its branch) is Abandoned too, and recovery takes that
    /// away now, as it would at the next start.
    pub(in crate::app) fn close_clone(&mut self, t: &store::Ticket) {
        let Some(id) = &t.clone_id else { return };
        let Some(r) = self.record(id) else { return };
        let record = &self.clones[r];
        match record.stage {
            Stage::Reserved if record.identity.is_some() || record.start.is_some() => {
                self.clones[r].stage = Stage::Abandoned;
                self.look_at(self.clones[r].clone(), false);
            }
            Stage::Reserved => {
                self.clones.remove(r);
            }
            Stage::Cloning => self.clones[r].stage = Stage::Abandoned,
            Stage::Ready => self.clones[r].stage = Stage::Closing,
            Stage::Closing | Stage::Kept | Stage::Abandoned => {}
        }
    }

    /// Looks at each record's folder on a worker of its own (`clone::observe`), within a time
    /// limit each; what's done with each (`clone::recover`) follows as each answers. Until then a
    /// record is used for nothing: its ticket's clone isn't made, and it doesn't close.
    pub(crate) fn recover_clones(&mut self) {
        self.say_held();
        for record in self.clones.clone() {
            self.look_at(record, true);
        }
        // What fetches of this state's records stopped part-way left in each repository
        // (`fetch::sweep`).
        let mut repos: Vec<(PathBuf, Vec<String>)> = Vec::new();
        for r in &self.clones {
            match repos.iter_mut().find(|(repo, _)| *repo == r.owner.repo) {
                Some((_, ids)) => ids.push(r.id.clone()),
                None => repos.push((r.owner.repo.clone(), vec![r.id.clone()])),
            }
        }
        let guards = self.guards();
        let writable = crate::sandbox::WriteList::new(&guards);
        let report = self.reporter();
        // Held records' too: what's theirs stays until the file is fixed.
        let ids: Vec<String> =
            guards.into_iter().map(|r| r.id).filter(|id| !id.is_empty()).collect();
        // And what lazy-fetch probes of records gone since left (`fetch::clear_probes`).
        let clones = store::state_dir().join("clones");
        if !repos.is_empty() || clones.is_dir() {
            std::thread::spawn(store::job(move || {
                let _ = report.caught(|| {
                    let Ok(host) = Host::here(&writable.look()) else { return };
                    for (repo, ids) in &repos {
                        clone::fetch::sweep(&host, repo, ids);
                    }
                    clone::fetch::clear_probes(&host, &host.state.join("clones"), &ids);
                });
            }));
        }
    }

    /// Ticket `i`'s record's imports, its wanted and published generations read the first time.
    fn imports(&mut self, id: &str) -> &mut Imports {
        let state = store::state_dir();
        self.imports.entry(id.to_string()).or_insert_with(|| {
            let published = clone::import::published(&state, id).map_or(0, |p| p.g);
            // What was wanted can't be told: one more is, so none wanted is lost, at the cost of
            // an import that may bring nothing.
            let wanted = clone::import::wanted(&state, id).unwrap_or(published + 1);
            Imports { wanted, published, ..Default::default() }
        })
    }

    /// Ticket `i`'s session's turn ended, or a refresh (`asked`) wants its branch: one more
    /// generation of its clone's work is wanted, saved, and imported once none is under way.
    pub(in crate::app) fn want_import(&mut self, i: usize, asked: bool) {
        let Some(id) = self.tickets.get(i).and_then(|tv| tv.t.clone_id.clone()) else { return };
        let imports = self.imports(&id);
        // Above any published too: a wanted file lost or damaged reads as 0, and a generation at
        // or below the published one would never be imported.
        let g = imports.wanted.max(imports.published) + 1;
        imports.wanted = g;
        if asked {
            imports.asked = g;
        }
        // What came of the last one is read again, whatever its files' times say.
        imports.stamps = None;
        // On the TUI's thread, as `tickets.json`'s saves are: one small file, written and synced
        // once per turn's end, never in a loop. A slow disk's sync holds the frame up as a save
        // does; a session can end turns no faster than it works.
        if let Err(e) = clone::import::want(&store::state_dir(), &id, g) {
            // Still wanted by this process; a restart before it's imported doesn't know.
            self.warn(format!("{}: {e}", self.tickets[i].t.display()));
        }
        self.import_wanted(i);
    }

    /// Reads what ticket `i`'s record's imports came to, if its files changed since they were
    /// last read: the note it shows, and the generation published. Some with a toast to show
    /// when the note is new.
    pub(in crate::app) fn read_imports(&mut self, i: usize) -> Option<String> {
        let id = self.tickets.get(i)?.t.clone_id.clone()?;
        let state = store::state_dir();
        let stamp = |path: PathBuf| {
            let m = std::fs::metadata(path).ok()?;
            Some((m.modified().ok()?, m.len()))
        };
        let stamps = [
            stamp(clone::import::result_path(&state, &id)),
            stamp(clone::import::importing_path(&state, &id)),
        ];
        let imports = self.imports(&id);
        if imports.stamps == Some(stamps) {
            return None;
        }
        imports.stamps = Some(stamps);
        let published = clone::import::published(&state, &id);
        // One whose write may not have lasted counts once its import, tried again, makes it last.
        let published = published.filter(|p| imports.retry.as_ref().is_none_or(|r| r.g != p.g));
        imports.published = imports.published.max(published.as_ref().map_or(0, |p| p.g));
        // The one place a retry goes: what an import's answer published is counted above, and
        // read here after each.
        if imports.retry.as_ref().is_some_and(|r| r.g <= imports.published) {
            imports.retry = None;
        }
        // Cut short, and not yet done again: taken up again by the poll, as it's still wanted.
        let marker = clone::import::importing(&state, &id);
        imports.interrupted = marker.as_ref().is_some_and(|m| {
            m.g > imports.published
                && imports.wanted > imports.published
                && clone::import::interrupted(m)
        });
        let note = match (imports.interrupted, &imports.retry) {
            (true, _) => Some((Fetch::NotFetched, CUT_SHORT.to_string())),
            (false, Some(r)) => Some(r.note.clone()),
            (false, None) => published.as_ref().and_then(note_of),
        };
        let tv = &mut self.tickets[i];
        let new = note != tv.fetch_note;
        tv.fetch_note = note;
        if new {
            self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let shown = tv.fetch_note.as_ref().filter(|_| new);
        shown.map(|n| fetch_toast(tv.t.display(), n))
    }

    /// Starts an import of ticket `i`'s branch from its clone on a worker (`clone::import`) for
    /// the generation wanted, if it's above the one published and the last tried, the clone is
    /// ready and not being recovered, and none of it is under way: so turns that end while one
    /// runs are imported together, by one more, at the latest generation.
    pub(in crate::app) fn import_wanted(&mut self, i: usize) -> bool {
        let Some(id) = self.tickets.get(i).and_then(|tv| tv.t.clone_id.clone()) else {
            return false;
        };
        let Some(r) = self.record(&id) else { return false };
        if self.clones[r].stage != Stage::Ready
            || self.recovering.contains_key(&id)
            || self.fetching.contains(&id)
        {
            return false;
        }
        let imports = self.imports(&id);
        let g = imports.wanted;
        let due = imports.retry.as_ref().is_some_and(|r| r.g == g && Instant::now() >= r.next);
        if g <= imports.published || g <= imports.tried && !due {
            return false;
        }
        imports.tried = g;
        let why = match imports.asked > imports.published {
            true => clone::fetch::Why::Asked,
            false => clone::fetch::Why::Turn,
        };
        self.spawn_import(r, g, why);
        true
    }

    /// Imports record `r`'s branch for generation `g` on a worker (`clone::import::run`), which
    /// answers with `Reply::Imported`; one at a time for each record (`fetching`).
    fn spawn_import(&mut self, r: usize, g: u64, why: clone::fetch::Why) {
        self.fetching.insert(self.clones[r].id.clone());
        let record = self.clones[r].clone();
        let writable = crate::sandbox::WriteList::new(&self.guards());
        let tx = self.tx.clone();
        let report = self.reporter();
        std::thread::spawn(store::job(move || {
            let ran = report
                .caught(|| {
                    let host = Host::here(&writable.look())?;
                    Ok(clone::import::run(&host, &record, g, why, FETCH_LIMIT))
                })
                .and_then(|ran| ran)
                .unwrap_or_else(clone::import::Ran::NotRun);
            let _ = tx.send(Msg::Clone(Reply::Imported { record: record.id, g, ran }));
        }));
    }

    /// An import of record `id` for generation `g` ended: what it came to is the ticket's note,
    /// and said: always for one a refresh asked for, and for a turn's only when the note is new.
    fn imported(&mut self, id: &str, g: u64, ran: clone::import::Ran) {
        use clone::import::Ran;
        self.fetching.remove(id);
        if self.record(id).is_some_and(|r| self.clones[r].stage == Stage::Closing) {
            return self.close_imported(id, g, ran);
        }
        let Some(i) = self.tickets.iter().position(|tv| tv.t.clone_id.as_deref() == Some(id))
        else {
            return;
        };
        let first = self.import_retry;
        let imports = self.imports(id);
        let asked = imports.asked != 0 && g >= imports.asked;
        if asked {
            imports.asked = 0;
        }
        // Came to nothing lasting: tried again, after a wait that grows with each try.
        let failed = match &ran {
            Ran::Published(p) => {
                imports.published = imports.published.max(p.g);
                None
            }
            // A newer one's outcome stands.
            Ran::Unpublished(_, None) => None,
            Ran::Unpublished(Ok(_), Some(why)) => Some((Fetch::Kept, why)),
            Ran::Unpublished(Err(_), Some(why)) | Ran::NotRun(why) => {
                Some((Fetch::NotFetched, why))
            }
        };
        let failing = failed.is_some();
        if let Some((fetch, why)) = failed {
            let tries = imports.retry.as_ref().filter(|r| r.g == g).map_or(0, |r| r.tries) + 1;
            let note = (fetch, format!("{}; it's tried again", crate::untrusted::line(why)));
            let next = Instant::now() + retry_wait(first, tries);
            imports.retry = Some(Retry { g, tries, next, note });
        }
        // Its files changed: read again, which sets the note, and lets the retry go once its
        // generation or a later one is published.
        imports.stamps = None;
        let new = self.read_imports(i);
        let name = self.tickets[i].t.display().to_string();
        match ran {
            Ran::Published(p) if asked => match note_of(&p) {
                None => self.toast(format!("Fetched {name}'s branch")),
                Some(n) => self.warn(fetch_toast(&name, &n)),
            },
            Ran::Unpublished(_, None) => {}
            // A failure a refresh asked about is said whatever it is; a turn's, when it's new.
            _ if asked && failing => {
                if let Some(n) = &self.tickets[i].fetch_note {
                    self.warn(fetch_toast(&name, n));
                }
            }
            _ => {
                if let Some(said) = new {
                    self.warn(said);
                }
            }
        }
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Takes each Closing record's close a step on: once its session is reaped, no import of its
    /// is under way and its last try's wait is up, its final import runs, for a generation above
    /// any wanted or published, saved first (`want`). What that comes to is `close_imported`'s.
    pub(in crate::app) fn advance_closes(&mut self) {
        self.look_at_kept();
        let closing: Vec<usize> =
            (0..self.clones.len()).filter(|&r| self.clones[r].stage == Stage::Closing).collect();
        let now = Instant::now();
        for r in closing {
            let record = &self.clones[r];
            let id = record.id.clone();
            let (repo, key) = (&record.owner.repo, &record.owner.key);
            // Its session's CLI, still on its way out: kept by the App, or by its ticket added
            // again meanwhile, which takes it over (`take_reaper`).
            let reaping = self.reapers.iter().any(|((r, k), p)| r == repo && k == key && !p.done())
                || self.tickets.iter().any(|tv| tv.t.is(repo, key) && tv.reaping());
            if reaping || self.recovering.contains_key(&id) || self.fetching.contains(&id) {
                continue;
            }
            let imports = self.imports(&id);
            let close = imports.close.get_or_insert_default();
            if close.next.is_some_and(|next| now < next) {
                continue;
            }
            if close.g == 0 || close.fresh {
                let g = imports.wanted.max(imports.published).max(close.g) + 1;
                if let Err(e) = clone::import::want(&store::state_dir(), &id, g) {
                    self.close_failed(&id, &unfetched(&e), true, false);
                    continue;
                }
                let imports = self.imports(&id);
                imports.wanted = g;
                // A turn's import that came to nothing is the close's to make now, at its own.
                imports.retry = None;
                let close = imports.close.get_or_insert_default();
                (close.g, close.fresh) = (g, false);
            }
            let g = self.imports(&id).close.as_ref().map_or(0, |c| c.g);
            self.spawn_import(r, g, clone::fetch::Why::Closing);
        }
    }

    /// Looks again at each kept record's folder, once a minute (`KEPT_LOOK`), on workers: one the
    /// user deleted, as they were told they may, is forgotten (`Action::Forget`), so its ticket can
    /// be added again.
    fn look_at_kept(&mut self) {
        if self.kept_looked.is_some_and(|t| t.elapsed() < KEPT_LOOK) {
            return;
        }
        self.kept_looked = Some(Instant::now());
        let kept: Vec<Record> = (self.clones.iter())
            .filter(|r| r.stage == Stage::Kept && !self.recovering.contains_key(&r.id))
            .cloned()
            .collect();
        for record in kept {
            self.look_at(record, false);
        }
    }

    /// An import of Closing record `id` for generation `g` ended. The close's own, published with
    /// something brought, makes it Kept; anything else from it is tried again. Another's (one
    /// under way as the close began) counts for nothing but what it published.
    fn close_imported(&mut self, id: &str, g: u64, ran: clone::import::Ran) {
        use clone::import::{Ran, State};
        let imports = self.imports(id);
        if let Ran::Published(p) = &ran {
            imports.published = imports.published.max(p.g);
        }
        if imports.close.as_ref().is_none_or(|c| c.g != g) {
            return;
        }
        let (why, fresh) = match ran {
            Ran::Published(p) if p.state != State::None => return self.closed(id, &p),
            // Nothing came across, and `g` is spent: another is taken.
            Ran::Published(p) => (p.why, true),
            Ran::Unpublished(_, None) => ("a newer outcome was published".to_string(), true),
            Ran::Unpublished(_, Some(why)) | Ran::NotRun(why) => (why, false),
        };
        self.close_failed(id, &unfetched(&why), true, fresh);
    }

    /// Closing record `id`'s last try came to nothing lasting (`said`, `unfetched` when its work
    /// didn't come across): said when that's new, and tried again after a wait that grows with
    /// each try; `fresh` when its generation is spent.
    fn close_failed(&mut self, id: &str, said: &str, unfetched: bool, fresh: bool) {
        let first = self.import_retry;
        let Some(r) = self.record(id) else { return };
        let key = self.clones[r].owner.key.clone();
        let close = self.imports(id).close.get_or_insert_default();
        close.tries += 1;
        close.next = Some(Instant::now() + retry_wait(first, close.tries));
        close.fresh |= fresh;
        close.unfetched = unfetched;
        if close.why.as_deref() != Some(said) {
            close.why = Some(said.to_string());
            self.warn(format!("{key}'s clone is still closing: {said}; it's tried again"));
        }
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Closing record `id`'s final import published `p`, which brought its work, or found its
    /// branch gone: it's Kept, said with its path and how to look inside or delete it, and closed
    /// off, as a session's files may make tools that read them run code (git's settings, say).
    fn closed(&mut self, id: &str, p: &clone::import::Published) {
        let Some(r) = self.record(id) else { return };
        self.clones[r].stage = Stage::Kept;
        if let Err(e) = self.try_save() {
            // Closing still, as saved: its close runs again, for another generation.
            self.clones[r].stage = Stage::Closing;
            let done = match p.commit {
                Some(_) => "its work was fetched",
                None => "its branch is gone from its clone",
            };
            let said = format!("{done}, but couldn't save that it's kept: {e}");
            return self.close_failed(id, &said, p.commit.is_none(), true);
        }
        self.imports(id).close = None;
        let record = &self.clones[r];
        let (key, path) = (record.owner.key.clone(), crate::untrusted::path(&record.path));
        let branch = crate::untrusted::line(&record.branch);
        let brought = match p.state {
            clone::import::State::Kept => crate::untrusted::line(&p.why),
            _ if p.why.is_empty() => format!("its work is on {branch}"),
            // Fetched, but the session wasn't on its branch, or dropped commits from it
            // (`import::settled`).
            _ => format!("its work on {branch} is fetched, but {}", crate::untrusted::line(&p.why)),
        };
        // A ticket waiting on this close for its new folder, on a branch that hasn't all its work:
        // the branch didn't move, or the session committed off it.
        if p.state == clone::import::State::Kept || !p.why.is_empty() {
            let owner = &record.owner;
            let left = match p.commit {
                Some(_) if p.state == clone::import::State::Kept => {
                    format!("its last clone's commits aren't on {branch}: {brought}")
                }
                _ => format!("its last clone: {brought}"),
            };
            let left = format!("{left}; that clone is kept at {path}");
            let waiting = self.tickets.iter_mut().filter(|tv| tv.t.agent.is_none());
            for tv in waiting.filter(|tv| tv.t.is(&owner.repo, &owner.key)) {
                if let Some(w) = &mut tv.t.pending_worktree {
                    w.left = Some(left.clone());
                }
            }
        }
        // Said once it's closed off, or couldn't be (`recovered`).
        let mut said = format!("{key}'s clone is kept at {path}: {brought}");
        let repo = &self.clones[r].owner.repo;
        let waits = |tv: &TicketView| tv.t.is(repo, &key) && tv.t.held() && !tv.t.sandboxed;
        if self.tickets.iter().any(waits) {
            said.push_str(&format!("; {key} {}", super::switch::WAITS));
        }
        // Whatever the clone holds, which isn't looked at: how to delete it comes next.
        said.push_str(". Uncommitted files, stashes and other branches are only in the clone");
        self.imports(id).kept_said = Some(said);
        self.recover_step(r, Step::Seal(At::Path));
    }

    /// What project `repo`'s Sandbox row says of its closed tickets' clones: those kept, by path,
    /// and those still closing, with why when a try came to nothing.
    pub(in crate::app) fn closed_clones(&self, repo: &Path) -> Option<String> {
        let ours = || self.clones.iter().filter(move |r| r.owner.repo == repo);
        let kept: Vec<String> = ours()
            .filter(|r| r.stage == Stage::Kept)
            .map(|r| crate::untrusted::path(&r.path))
            .collect();
        let closing: Vec<String> = ours()
            .filter(|r| r.stage == Stage::Closing)
            .map(|r| match self.close_why(&r.id) {
                Some(why) => format!("{}'s ({why})", r.owner.key),
                None => format!("{}'s", r.owner.key),
            })
            .collect();
        let mut said = Vec::new();
        if !kept.is_empty() {
            said.push(format!(
                "Kept clones, closed off ({} F opens their folders): {}",
                crate::keys::prefix(),
                kept.join(", ")
            ));
        }
        if !closing.is_empty() {
            said.push(format!("Clones still closing: {}", closing.join("; ")));
        }
        (!said.is_empty()).then(|| said.join(" · "))
    }

    /// What deleting project `repo` forgets (`let_go`), for its dialog: each kept clone, and each
    /// whose close keeps failing, by its ticket and path, and whether its last work was fetched.
    pub(crate) fn forgotten_clones(&self, repo: &Path) -> Vec<String> {
        (self.clones.iter())
            .filter(|r| r.owner.repo == repo && self.let_go_with_project(r))
            .map(|r| {
                let close = self.imports.get(&r.id).and_then(|i| i.close.as_ref());
                let unfetched = work_unfetched(r, close.map(|c| c.unfetched));
                forgotten(&r.owner.key, &crate::untrusted::path(&r.path), unfetched, Ok(()))
            })
            .collect()
    }

    /// Whether `record` goes with its project when that's deleted: Kept, or Closing with a close
    /// that has failed, which may never finish (its repository gone, say). Not one still trying.
    pub(in crate::app) fn let_go_with_project(&self, record: &Record) -> bool {
        match record.stage {
            Stage::Kept => true,
            Stage::Closing => self.close_why(&record.id).is_some(),
            _ => false,
        }
    }

    /// Forgets `records`, their project deleted (which its dialog named, with what of them is
    /// lost): their folders stay where they are, closed off on a worker if they aren't yet, which
    /// then says project `name` is deleted, and where each clone is, and what of them wasn't
    /// fetched.
    pub(in crate::app) fn let_go(&mut self, name: String, records: Vec<Record>) {
        let said: Vec<(Record, bool)> = (records.into_iter())
            .map(|r| {
                let close = self.imports.remove(&r.id).and_then(|i| i.close);
                let unfetched = work_unfetched(&r, close.map(|c| c.unfetched));
                (r, unfetched)
            })
            .collect();
        let tx = self.tx.clone();
        std::thread::spawn(store::job(move || {
            let mut all_sealed = true;
            let lines: Vec<String> = (said.into_iter())
                .map(|(r, unfetched)| {
                    let shut = match r.sealed {
                        true => Ok(()),
                        false => folder::seal(&r, At::Path),
                    };
                    all_sealed &= shut.is_ok();
                    forgotten(&r.owner.key, &crate::untrusted::path(&r.path), unfetched, shut)
                })
                .collect();
            let how = kept_how(all_sealed);
            let said = format!("Deleted project {name}: {}. {how}", lines.join("; "));
            let _ = tx.send(Msg::Toast(Level::Warn, said));
        }));
    }

    /// Why Closing record `id`'s close hasn't finished, once a try of it came to nothing.
    pub(in crate::app) fn close_why(&self, id: &str) -> Option<&str> {
        self.imports.get(id)?.close.as_ref()?.why.as_deref()
    }

    /// Opens the folders the kept clones are in (`ctrl+a F`): the selected ticket's project's, or
    /// every project's when it has none. Each is closed off, so it's its folder that opens, and
    /// the toast names them. Where no browser opens here, their paths are copied.
    pub(in crate::app) fn open_kept(&mut self) {
        let repo = self.selected().map(|tv| tv.t.repo.clone());
        let kept = |repo: Option<&Path>| -> Vec<PathBuf> {
            (self.clones.iter())
                .filter(|r| r.stage == Stage::Kept && repo.is_none_or(|p| r.owner.repo == p))
                .map(|r| r.path.clone())
                .collect()
        };
        let mut paths = kept(repo.as_deref());
        if paths.is_empty() {
            paths = kept(None);
        }
        if paths.is_empty() {
            return self.toast("No clones are kept");
        }
        let shown: Vec<String> = paths.iter().map(|p| crate::untrusted::path(p)).collect();
        let mut folders: Vec<&Path> = paths.iter().filter_map(|p| p.parent()).collect();
        folders.sort();
        folders.dedup();
        let ssh = self.machine.as_ref().is_some_and(|m| m.ssh);
        let opened = !ssh && folders.iter().all(|f| (self.open_url)(&f.to_string_lossy()));
        let n = paths.len();
        let clones = if n == 1 { "clone" } else { "clones" };
        let sealed = (self.clones.iter()).all(|r| !paths.contains(&r.path) || r.sealed);
        if opened {
            self.toast(format!(
                "Opened the folder of the kept {clones}: {}. {}",
                shown.join(", "),
                kept_how(sealed)
            ));
        } else {
            self.copy_as(shown.join("\n"), Some(format!("the kept {clones}' paths")));
        }
    }

    /// Looks at `record`'s folder on a worker, within a time limit, for recovery (`seen`): at
    /// taskman's start (`start`), or now.
    fn look_at(&mut self, record: Record, start: bool) {
        self.recovering.insert(record.id.clone(), None);
        let tx = self.tx.clone();
        std::thread::spawn(store::job(move || {
            let id = record.id.clone();
            let (seen_tx, seen_rx) = mpsc::channel();
            let r = record.clone();
            std::thread::spawn(store::job(move || {
                let _ = seen_tx.send(clone::observe(&r));
            }));
            let seen = seen_rx.recv_timeout(OBSERVE_LIMIT).unwrap_or_else(|_| {
                let why = no_answer(&record);
                let unknown = Found::Unknown(why);
                Seen { at_path: unknown.clone(), removing: unknown, device: None, unmounted: None }
            });
            let _ = tx.send(Msg::Clone(Reply::Seen { record: id, seen, start }));
        }));
    }

    /// What's done with record `id`, from what was seen at its path (`clone::recover`), at
    /// taskman's start (`start`) or as its ticket closed.
    fn seen(&mut self, id: &str, seen: &Seen, start: bool) {
        let Some(r) = self.record(id) else {
            self.recovering.remove(id);
            return;
        };
        // Its device as seen in this boot, once its token says the folder is the record's: kept
        // from here on, if it's saved (`clone::renewed`).
        let renewed = clone::renewed(&self.clones[r], seen);
        if let Some(identity) = renewed {
            self.clones[r].identity = Some(identity);
        }
        let owned = owner_of(&self.tickets, &self.clones[r]);
        // No ticket's, with a folder an attempt left: taken away as a closed ticket's would be.
        let record = &self.clones[r];
        if owned.is_none() && record.stage == Stage::Reserved && record.identity.is_some() {
            self.clones[r].stage = Stage::Abandoned;
        }
        let action = clone::recover(&self.clones[r], owned.is_some(), seen);
        let key = self.clones[r].owner.key.clone();
        // A kept record looked at again in this run (`look_at_kept`) is only forgotten, once its
        // folder is gone: what else is seen waits for the next start, unsaid.
        if !start && self.clones[r].stage == Stage::Kept && action != Action::Forget {
            self.recovering.remove(id);
            return;
        }
        match action {
            Action::Keep => {
                self.recovering.remove(id);
            }
            Action::Drop if self.clones[r].start.is_some() => self.recover_step(r, Step::Drop),
            Action::Drop => {
                self.clones.remove(r);
                self.recovering.remove(id);
                self.save();
            }
            // Said as its ticket closed, or at the start before: forgotten now, its folder left as
            // it is, as nothing of its own is known to be there. Its branch goes by its rule.
            Action::Leave(_) if start => {
                let folder = crate::untrusted::path(&self.clones[r].path);
                let then = if self.clones[r].start.is_some() {
                    "is forgotten once its branch is looked at"
                } else {
                    "is forgotten"
                };
                self.warn(format!(
                    "{key}'s clone {then}: the folder at {folder} isn't one taskman can tell is \
                     its own, so it's left as it is"
                ));
                if self.clones[r].start.is_some() {
                    self.recover_step(r, Step::Drop);
                } else {
                    self.clones.remove(r);
                    self.recovering.remove(id);
                    self.save();
                }
            }
            Action::Leave(why) => {
                self.recovering.remove(id);
                self.warn(format!("{key}'s clone: {why}"));
            }
            Action::Wait(why) => {
                let why = format!("this run: {why}");
                self.warn(format!("{key}'s clone is left alone {why}"));
                self.recovering.insert(id.to_string(), Some(why));
            }
            Action::Retry { why } => {
                self.recovering.remove(id);
                // Its folder isn't there (or isn't its own): only its branch may be left.
                self.retry_clone(r, why, true, false);
            }
            Action::Clear { then_drop } => self.recover_step(r, Step::Clear { then_drop }),
            Action::FinishRemoving => self.recover_step(r, Step::Finish),
            Action::Close => {
                self.clones[r].stage = Stage::Closing;
                self.recovering.remove(id);
                self.save();
            }
            Action::Kept { seal, why } => {
                self.clones[r].stage = Stage::Kept;
                self.save();
                self.warn(format!("{key}'s clone is kept: {why}"));
                if seal {
                    self.recover_step(r, Step::Seal(At::Path));
                } else {
                    self.recovering.remove(id);
                }
            }
            Action::Seal(at) => self.recover_step(r, Step::Seal(at)),
            Action::Forget => {
                self.recovering.remove(id);
                let record = self.clones.remove(r);
                if let Err(e) = self.try_save() {
                    self.clones.insert(r, record);
                    return self.warn(format!("{key}'s clone: couldn't forget it: {e}"));
                }
                self.imports.remove(id);
                let path = crate::untrusted::path(&record.path);
                self.toast(format!(
                    "{key}'s kept clone at {path} is gone, so it's forgotten; {key} can be added \
                     again"
                ));
            }
        }
        if renewed.is_some() {
            self.save();
        }
    }

    /// Back to Reserved, for its ticket to make it again: at once, or once the user presses
    /// Enter, when something was left that it says (`why`). What's still there of the attempt
    /// before stays on the record (its identity unless `folder_gone`, its `start` unless
    /// `branch_undone`), for the retry to take away first (`leftovers`). Left as it was this
    /// run when that can't be saved.
    fn retry_clone(
        &mut self,
        r: usize,
        why: Option<String>,
        folder_gone: bool,
        branch_undone: bool,
    ) {
        let before = self.clones[r].clone();
        let record = &mut self.clones[r];
        record.stage = Stage::Reserved;
        if folder_gone {
            record.identity = None;
        }
        if branch_undone {
            record.start = None;
        }
        if let Err(e) = self.try_save() {
            self.clones[r] = before;
            let key = self.clones[r].owner.key.clone();
            let why = format!("this run: couldn't save what was found: {e}");
            self.warn(format!("{key}'s clone is left alone {why}"));
            self.recovering.insert(self.clones[r].id.clone(), Some(why));
            return;
        }
        if let Some(i) = owner_of(&self.tickets, &self.clones[r]) {
            let pending = self.tickets[i].t.pending_worktree.get_or_insert_default();
            pending.error = why;
            self.save();
        }
    }

    /// Runs recovery's `step` for record `r` on a worker.
    fn recover_step(&mut self, r: usize, step: Step) {
        let mut record = self.clones[r].clone();
        // A kept clone's branch that a later clone of the ticket's took over (`prefix S`) is that
        // one's now: forgetting this record leaves it, as it would an adopted branch.
        let common = |repo: &Path| self.commons.get(repo).cloned();
        let shared = |o: &Record| {
            o.id != record.id
                && o.branch == record.branch
                && (o.owner.repo == record.owner.repo
                    || common(&o.owner.repo).is_some_and(|c| Some(c) == common(&record.owner.repo)))
        };
        record.adopted |= self.clones.iter().any(shared);
        let writable = crate::sandbox::WriteList::new(&self.guards());
        let tx = self.tx.clone();
        let report = self.reporter();
        std::thread::spawn(store::job(move || {
            let id = record.id.clone();
            let (done_tx, done_rx) = mpsc::channel();
            let r = record.clone();
            std::thread::spawn(store::job(move || {
                let res = report.caught(|| run_step(&r, step, &writable.look())).and_then(|r| r);
                let _ = done_tx.send(res);
            }));
            let res = done_rx.recv_timeout(STEP_LIMIT).or_else(|_| {
                let why = format!(
                    "{} hasn't finished after {} seconds; is its drive mounted?",
                    crate::untrusted::path(&record.path),
                    STEP_LIMIT.as_secs()
                );
                let _ = tx.send(Msg::Clone(Reply::Stalled { record: id.clone(), why }));
                done_rx.recv()
            });
            let res = res.unwrap_or_else(|_| Err("its step stopped without an answer".into()));
            let _ = tx.send(Msg::Clone(Reply::Recovered { record: id, step, res }));
        }));
    }

    /// A recovery step finished for record `id`.
    fn recovered(&mut self, id: &str, step: Step, res: Result<Option<String>, String>) {
        self.recovering.remove(id);
        let Some(r) = self.record(id) else { return };
        let key = self.clones[r].owner.key.clone();
        if let Ok(Some(kept)) = &res {
            self.warn(format!("{key}'s clone: {kept}"));
        }
        match (step, res) {
            (Step::Clear { then_drop: true, .. } | Step::Drop | Step::Finish, Ok(_)) => {
                self.clones.remove(r);
            }
            (Step::Clear { then_drop: false, .. }, Ok(_)) => {
                return self.retry_clone(r, None, true, true);
            }
            (Step::Seal(_), Ok(_)) => {
                self.clones[r].sealed = true;
                if let Some(said) = self.imports.get_mut(id).and_then(|i| i.kept_said.take()) {
                    self.warn(format!("{said}. {}", kept_how(true)));
                }
            }
            (Step::Seal(_), Err(why))
                if self.imports.get(id).is_some_and(|i| i.kept_said.is_some()) =>
            {
                let said =
                    self.imports.get_mut(id).and_then(|i| i.kept_said.take()).unwrap_or_default();
                self.warn(format!(
                    "{said}. The clone couldn't be closed off: {why}. {}",
                    kept_how(false)
                ));
            }
            (Step::Finish, Err(why)) => {
                self.clones[r].stage = Stage::Kept;
                self.warn(format!("{key}'s clone is kept: {why}"));
            }
            (Step::Clear { then_drop: false, .. }, Err(why)) => {
                return self.retry_clone(r, Some(why), false, false);
            }
            (_, Err(why)) => self.warn(format!("{key}'s clone: {why}")),
        }
        self.save();
    }
}

/// Takes away what an earlier attempt at `record`'s clone left, before it's made again: its folder
/// by its identity, and its branch by its `set` ref (`make::undo_branch`'s rules). On a worker.
fn leftovers(record: &Record, writable: &[PathBuf]) -> Result<(), String> {
    // Only what taskman put there first, on its token: a folder a session had (its Ready lost
    // from the saved state) or a clone cut short is kept, and the user told.
    if record.identity.is_some() {
        folder::clear(record, At::Path, true)?;
    }
    if record.start.is_some() {
        let host = Host::here(writable)?;
        make::undo_branch(&host, &record.owner.repo, record)?;
    }
    Ok(())
}

/// What's said of a record whose folder didn't answer in time.
fn no_answer(record: &Record) -> String {
    format!("{} didn't answer in time; is its drive mounted?", crate::untrusted::path(&record.path))
}

/// A fresh token for an attempt at a clone.
fn fresh_token() -> Result<String, String> {
    crate::util::random_hex().map_err(|e| format!("couldn't make the clone's token: {e}"))
}

/// Builds `record`'s clone, on creation `n`'s worker: its branch, its folder and the repository
/// in it, each change the UI must save first sent to it (`Reply::Save`) and waited for. A step
/// that fails takes away what this attempt made: the folder (its identity checked) and the
/// branch with its `set` ref (only while both are where they were made).
fn build(
    tx: &Sender,
    n: u64,
    mut record: Record,
    track: bool,
    writable: &[PathBuf],
    others: &[Record],
    projects: &[PathBuf],
) -> Result<Option<String>, Failed> {
    let nothing = Failed::nothing;
    let saved = |change: Change| {
        let (ack, acked) = mpsc::channel();
        let id = record.id.clone();
        let sent = tx.send(Msg::Clone(Reply::Save { n, record: id, change, ack }));
        sent.is_ok() && acked.recv().unwrap_or(false)
    };
    let host = Host::here(writable).map_err(nothing)?;
    let drives = crate::sandbox::drives().map_err(nothing)?;
    // Again, as the folder is made only now: something may have been put there since.
    clone::check_path(&record.path, &record.real, others, projects, &[], &drives)
        .map_err(nothing)?;
    let repo = record.owner.repo.clone();
    let undo = |record: &Record, why: String, folder_gone: bool| {
        let kept = make::undo_branch(&host, &repo, record);
        let branch_undone = kept.is_ok();
        let why = match kept {
            Ok(None) => why,
            Ok(Some(k)) | Err(k) => format!("{why}; {k}"),
        };
        Failed { why, folder_gone, branch_undone }
    };
    let tip = make::branch(&host, &repo, &record, track).map_err(nothing)?;
    if record.start.as_deref() != Some(&tip) {
        if !saved(Change::Start(tip.clone())) {
            return Err(undo(
                &record,
                "stopped: its ticket closed, or the state couldn't be saved".into(),
                true,
            ));
        }
        record.start = Some(tip);
    }
    let identity = match folder::make(&record) {
        Ok(identity) => identity,
        Err(why) => return Err(undo(&record, why, true)),
    };
    let stopped = "stopped: its ticket closed, or the state couldn't be saved";
    if !saved(Change::Identity(identity)) {
        // Not saved, so tidied as a folder whose identity isn't known: only what's empty goes.
        let gone = folder::clear(&record, At::Path, true);
        let why = match &gone {
            Ok(_) => stopped.to_string(),
            Err(e) => format!("{stopped}; {e}"),
        };
        return Err(undo(&record, why, gone.is_ok()));
    }
    record.identity = Some(identity);
    match make::repository(&host, &repo, &record) {
        Ok(note) => Ok(note),
        Err(why) => {
            let gone = folder::delete(&record, At::Path, true);
            let why = match &gone {
                Ok(_) => why,
                Err(e) => format!("{why}; {e}"),
            };
            Err(undo(&record, why, gone.is_ok()))
        }
    }
}

/// Recovery's `step` for `record`, on a worker: Some with what to say of a branch its rule kept
/// (moved, in use, the default), which the record goes without all the same.
fn run_step(record: &Record, step: Step, writable: &[PathBuf]) -> Result<Option<String>, String> {
    let ends = !matches!(step, Step::Seal(_));
    let drops = matches!(step, Step::Drop | Step::Finish | Step::Clear { then_drop: true, .. });
    let said = step_done(record, step, writable)?;
    // The record goes: what its lazy-fetch probes left, a hook killed part-way, goes with it.
    if ends && let Ok(host) = Host::here(writable) {
        clone::fetch::clear_record_probes(&host, &record.id);
        // And once it's dropped, what its fetches counted and its imports said: a clone made
        // again keeps them.
        if drops {
            clone::fetch::clear_record_files(&host, &record.id);
        }
    }
    Ok(said)
}

fn step_done(record: &Record, step: Step, writable: &[PathBuf]) -> Result<Option<String>, String> {
    let undo = |host: &Host| make::undo_branch(host, &record.owner.repo, record);
    match step {
        Step::Clear { then_drop } => {
            let host = Host::here(writable)?;
            folder::clear(record, At::Path, !then_drop)?;
            undo(&host)
        }
        Step::Drop => undo(&Host::here(writable)?),
        Step::Finish => folder::clear(record, At::Removing, false).map(|_| None),
        Step::Seal(at) => folder::seal(record, at).map(|()| None),
    }
}
