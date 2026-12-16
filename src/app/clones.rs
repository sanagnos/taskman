//! Sandboxed sessions' clones in the TUI: making one for a ticket (`create_clone`), what closing
//! the ticket does to its record (`close_clone`), and what's done with each record at start
//! (`recover_clones`). Only this thread changes a record, and each change is saved before the step
//! it allows. Workers report back as `Msg::Clone` with the record's id and the creation's
//! (`clone_creations`), and a reply whose record is gone, or isn't the creation's, is dropped.

use super::sync::Sender;
use super::{App, Id, Msg, TicketView};
use crate::clone::{self, Action, At, Found, Record, Seen, Stage, folder, make};
use crate::jail::Host;
use crate::store;
use crate::tracker::{Access, FetchError, Text};
use crate::worktree;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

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
    /// A fetch answered (`fetch_clone`): one a refresh asked for, or one a turn's end started.
    Fetched { record: String, res: Result<clone::fetch::Fetched, String>, asked: bool },
}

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
    /// Delete (or, `tidy`, tidy) the folder and undo the branch, then drop the record or make
    /// it again.
    Clear { tidy: bool, then_drop: bool },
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
    fn record(&self, id: &str) -> Option<usize> {
        self.clones.iter().position(|r| r.id == id)
    }

    /// Makes the sandboxed ticket `i`'s clone in the background, as `create_worktree` makes a
    /// worktree: its session waits for it. A ticket whose record is Reserved (an attempt that
    /// failed) makes it again with that record's branch and path; one whose record is anything
    /// else isn't made again, and says why.
    pub(in crate::app) fn create_clone(&mut self, p: usize, i: usize) {
        let retry = match self.tickets[i].t.clone_id.as_deref().map(|id| self.record(id)) {
            None => None,
            Some(None) => {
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
        let records = self.clones.clone();
        let writable = crate::sandbox::WriteList::new(&self.clones);
        let projects: Vec<PathBuf> = self.projects.iter().map(|p| p.repo.clone()).collect();
        // Worktrees, and those being made, whose folders aren't the guard's to know yet.
        let worktrees: Vec<PathBuf> = (self.tickets.iter())
            .filter(|tv| tv.t.clone_id.is_none())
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
                        Record { token: fresh_token()?, identity: None, start: None, ..r }
                    }
                    None => Record::reserve(owner, &folder, &branch, &default)?,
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
            Reply::Fetched { record, res, asked } => self.fetched(&record, res, asked),
            Reply::Stalled { record, why } => {
                if let Some(r) = self.record(&record) {
                    let key = self.clones[r].owner.key.clone();
                    let why = format!("until its step finishes: {why}");
                    self.warn(format!("{key}'s clone is left alone {why}"));
                    self.recovering.insert(record, Some(why));
                }
            }
        }
        self.fetch_wanted_now();
    }

    /// Fetches each clone a turn's end wanted fetched that can be now: its fetch answered, it's
    /// recovered, it's ready. Only a clone's reply changes those, so after each. A record whose
    /// ticket is gone is wanted no more.
    fn fetch_wanted_now(&mut self) {
        let wanted: Vec<String> = self.fetch_wanted.iter().cloned().collect();
        for id in wanted {
            let i = self.tickets.iter().position(|tv| tv.t.clone_id.as_deref() == Some(&*id));
            if i.is_none_or(|i| self.fetch_clone(i, false)) {
                self.fetch_wanted.remove(&id);
            }
        }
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
        let taken = self.clones.iter().filter(|r| r.id != record.id).find(|r| {
            r.holds(&record.path)
                || r.holds(&record.real)
                || record.holds(&r.path)
                || record.holds(&r.real)
                || (same_repo.contains(&r.owner.repo) && r.branch == record.branch)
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
        let writable = crate::sandbox::WriteList::new(&self.clones);
        let others: Vec<Record> =
            self.clones.iter().filter(|r| r.id != record.id).cloned().collect();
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
        let record = &mut self.clones[r];
        record.stage = Stage::Ready;
        let (path, branch) = (record.path.clone(), record.branch.clone());
        if let Some(i) = owner {
            let t = &mut self.tickets[i].t;
            (t.cwd, t.branch) = (path.clone(), Some(branch.clone()));
            (t.pending_worktree, t.created_worktree) = (None, false);
        }
        if let Err(e) = self.try_save() {
            self.clones[r] = before.0;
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
            let note = note.map(|n| format!("; {n}")).unwrap_or_default();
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
        let why = self.recovering.get(t.clone_id.as_ref()?)?;
        Some(match why {
            None => {
                format!("{}'s clone is still being looked at; try again in a moment", t.display())
            }
            Some(why) => format!("{}'s clone is left alone {why}", t.display()),
        })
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
        let writable = crate::sandbox::WriteList::new(&self.clones);
        let report = self.reporter();
        let ids: Vec<String> = self.clones.iter().map(|r| r.id.clone()).collect();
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

    /// Fetches ticket `i`'s branch from its clone on a worker (`clone::fetch`), as a refresh asks
    /// (`asked`) or at a turn's end its outbox shows (`app::poll`): only a clone that's ready and
    /// not being recovered, and one fetch of it at a time.
    pub(in crate::app) fn fetch_clone(&mut self, i: usize, asked: bool) -> bool {
        let Some(id) = self.tickets.get(i).and_then(|tv| tv.t.clone_id.clone()) else {
            return false;
        };
        let Some(r) = self.record(&id) else { return false };
        if self.clones[r].stage != Stage::Ready || self.recovering.contains_key(&id) {
            return false;
        }
        if !self.fetching.insert(id.clone()) {
            return false;
        }
        let record = self.clones[r].clone();
        let writable = crate::sandbox::WriteList::new(&self.clones);
        let tx = self.tx.clone();
        let report = self.reporter();
        std::thread::spawn(store::job(move || {
            let res = report
                .caught(|| {
                    let host = Host::here(&writable.look())?;
                    clone::fetch::fetch(&host, &record, clone::fetch::Why::Asked, FETCH_LIMIT)
                })
                .and_then(|r| r);
            let _ = tx.send(Msg::Clone(Reply::Fetched { record: record.id, res, asked }));
        }));
        true
    }

    /// A fetch of record `id` answered: its note goes beside the ticket's status file
    /// (`hook::write_fetched`), and is taken as read, as a toast says it now: always for one a
    /// refresh asked for, and for a turn's only when its note is new.
    fn fetched(&mut self, id: &str, res: Result<clone::fetch::Fetched, String>, asked: bool) {
        self.fetching.remove(id);
        let Some(i) = self.tickets.iter().position(|tv| tv.t.clone_id.as_deref() == Some(id))
        else {
            return;
        };
        let note = match res {
            Ok(f) => f.kept.map(|why| (false, why)),
            Err(why) => Some((true, why)),
        };
        let tv = &mut self.tickets[i];
        let status = store::status_file(&tv.t.repo, &tv.t.key);
        crate::hook::write_fetched(&status, note.as_ref().map(|(n, w)| (*n, w.as_str())));
        let path = crate::hook::fetched_path(&status);
        tv.fetch_stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let shown = note.map(|(none, why)| (none, crate::untrusted::line(&why)));
        let new = shown != tv.fetch_note;
        tv.fetch_note = shown.clone();
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        let name = tv.t.display().to_string();
        match shown {
            None if asked => self.toast(format!("Fetched {name}'s branch")),
            None => {}
            Some(n) if asked || new => self.warn(super::poll::fetch_toast(&name, &n)),
            Some(_) => {}
        }
        // A turn that ended meanwhile, its commits maybe past what this fetch saw, is fetched
        // once this reply is handled (`fetch_wanted_now`).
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
                Seen { at_path: unknown.clone(), removing: unknown, device: None }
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
            Action::Delete { then_drop } => {
                self.recover_step(r, Step::Clear { tidy: false, then_drop });
            }
            Action::Tidy { then_drop } => {
                self.recover_step(r, Step::Clear { tidy: true, then_drop });
            }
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
        let record = self.clones[r].clone();
        let writable = crate::sandbox::WriteList::new(&self.clones);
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
            (Step::Seal(_), Ok(_)) => self.clones[r].sealed = true,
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
    // A deletion cut short takes the token last: what it left is empty, which a tidy takes.
    if record.identity.is_some() && folder::delete(record, At::Path, true).is_err() {
        folder::tidy(record, At::Path)?;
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
        let gone = folder::tidy(&record, At::Path);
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
        Step::Clear { tidy, .. } => {
            let host = Host::here(writable)?;
            if tidy {
                folder::tidy(record, At::Path)?;
            } else {
                folder::delete(record, At::Path, true)?;
            }
            undo(&host)
        }
        Step::Drop => undo(&Host::here(writable)?),
        Step::Finish => match folder::delete(record, At::Removing, false) {
            Ok(_) => Ok(None),
            // A deletion cut short where neither a token nor a birth time can tell: what's
            // left is empty, at taskman's own name.
            Err(_) => folder::tidy(record, At::Removing).map(|_| None),
        },
        Step::Seal(at) => folder::seal(record, at).map(|()| None),
    }
}
