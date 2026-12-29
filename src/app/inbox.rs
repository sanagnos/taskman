//! The TUI's side of `taskman add`, `taskman close` and `taskman title`: requests taken from the
//! inbox folder on each status poll (`taskman project add`'s and `taskman wake`'s too, answered in
//! `project_ask.rs` and `wake.rs`), agents and sessions' new tickets waiting for the user's
//! approval, closes waiting until nothing refers to a ticket by its place in the list, and the
//! replies (see `add.rs`, `close.rs` and `title.rs` for the commands).

use super::ask::{Guard, Seen};
use super::sync::Msg;
use super::ticket::{Added, merged_head, own_worktree};
use super::tickets::Closed;
use super::{AgentAsk, App, Asking, FormKind, Mode, Scroll};
use crate::session::Reaper;
use crate::store::{self, Base, Ticket};
use crate::ticket_key;
use crate::tracker::{Access, Created};
use crate::{add, close, github, resume, untrusted, util, worktree};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How often `inbox/alive` is rewritten. Commands count the TUI as running for 3 s after the last
/// write (`add::ALIVE`), which leaves room for a slow pass; the inbox itself is still read on every
/// status poll.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(1);

/// Whether the pass at `now` rewrites `inbox/alive`, last written at `last`: the first pass does,
/// then one at least `HEARTBEAT_EVERY` later. What it holds doesn't change while taskman runs, so
/// the write is only for its time.
fn heartbeat_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|t| now.saturating_duration_since(t) >= HEARTBEAT_EVERY)
}

/// A reply's line for a toast: as it was built, from parts each cleaned for where it stands (a
/// title on one line, a folder as it's named). Cleaning the whole line again as one field
/// (`untrusted::line`) joined the spaces in a folder's name, so the toast named another folder
/// than the reply did. Only what breaks a line, which no reply line has, is taken out: line
/// breaks, tabs, and the line and paragraph separators.
pub(super) fn toast_line(text: &str) -> String {
    untrusted::clean(text).replace(['\n', '\t', '\u{2028}', '\u{2029}'], " ")
}

/// The reply for agent `t`, just added by `taskman add` to `project`: its session starts at once,
/// named `session`, unless its CLI's usage limit holds it, for the reason `held` gives.
fn added_agent_line(t: &Ticket, project: &str, session: &str, held: Option<String>) -> String {
    let project = untrusted::line(project);
    if let Some(why) = held {
        return format!("Added agent ✦ {} to {project}. {}", t.display(), waits_for_user(&why));
    }
    let start = format!("Added agent ✦ {} to {project}. Its session is starting", t.display());
    if t.cli.messages_agents() {
        format!(
            "{start}: message it as {session} once ListAgents lists it, or from Codex with \
             send_message to {}",
            t.display()
        )
    } else {
        let cli = t.cli.label();
        format!("{start} in {cli}: message it with `taskman send {}`", t.display())
    }
}

/// What `taskman add` is told of a session it added that the usage limit holds, `why` the
/// limit's own words (`App::limit_refusal`): added, and not starting, so the agent doesn't wait
/// for it to be listed.
fn waits_for_user(why: &str) -> String {
    format!("Its session waits for the user to start it: {why}")
}

/// Why project `project`'s tracker can't create a ticket, which needs a client.
fn cant_create(access: Access, project: &str) -> String {
    let (prefix, project) = (crate::keys::prefix(), untrusted::line(project));
    match access {
        Access::Client(_) | Access::NoTracker => format!("{project} has no tracker"),
        Access::NoAccount(provider, _) => format!(
            "no {} account picked for project {project}; pick or add one in its settings ({prefix} ,)",
            provider.label()
        ),
        Access::Reading => "the account's token couldn't be read".into(),
        Access::Failed(e) => format!(
            "{e}; check the account's token, or pick another in the project's settings ({prefix} ,)"
        ),
    }
}

impl App {
    /// Adds what `taskman add` asked for and answers it. Runs on every status poll, and at the
    /// first tick for requests queued while taskman was closed.
    pub(super) fn take_inbox(&mut self) {
        // The limits first, by the readings the poll before this took: what's answered here
        // goes by them (a wake is refused at a limit, an added session is said to wait), as do
        // the starts and the stops that follow in the tick. They change with a reading, here,
        // or with a setting (`submit_general`), so nothing goes by a limit that has gone. What
        // the look has to say is raised last, or a request answered in the same pass would
        // take its place in the footer: a limit reached is said once.
        let limits_said = self.limit_look(util::now());
        let now = Instant::now();
        // A write that failed is tried again on the next pass.
        if heartbeat_due(self.heartbeat_at, now) && add::heartbeat() {
            self.heartbeat_at = Some(now);
        }
        self.watch_looks();
        let mut toasts = Vec::new();
        for (id, req) in add::take() {
            // Past the time the command waits for a reply as it's taken: it was queued while
            // taskman was closed. Decided here, as an agent's request is past it by the time the
            // user has read the dialog.
            let closed = add::queued(&req, util::now());
            if req.wakes() {
                self.wake_requested(id, req, closed);
                continue;
            }
            if req.sends() {
                self.send_requested(id, req, closed);
                continue;
            }
            if req.close.is_some() {
                self.close_requested(id, req);
                continue;
            }
            if req.decision().is_some() {
                self.decision_requested(id, req, closed);
                continue;
            }
            // Answered once the user has, so the session hears what became of its ticket.
            if !req.new_tickets().is_empty() {
                match self.creates_in(&req) {
                    Ok(_) => self.ask_user(Asking { id, req, closed, folder: None }),
                    Err(e) => add::reply(&id, &req, &[add::Line::err(e)]),
                }
                continue;
            }
            if req.project().is_some() {
                self.project_requested(id, req, closed);
                continue;
            }
            if let Err(e) = self.can_fork(&req) {
                add::reply(&id, &req, &[add::Line::err(e)]);
                continue;
            }
            if req.agent().is_some() {
                self.ask_user(Asking { id, req, closed, folder: None });
                continue;
            }
            // No dialog, so nobody asked for its session but the agent: held at the limit.
            let (lines, toast) = self.add_requested(&req, closed, false);
            add::reply(&id, &req, &lines);
            toasts.extend(toast);
            self.dirty.store(true, Ordering::Relaxed);
        }
        self.answer_wakes();
        self.deliver_messages();
        if !toasts.is_empty() {
            self.toast(toasts.join(" · "));
        }
        self.say_limits(limits_said);
    }

    /// Starts on what `taskman close` asked for. The tickets it depends on get a fresh PR lookup
    /// first, as their panels may be a minute old or, at startup, empty: whether a PR merged
    /// decides `--merged`, and its head is what the removal check counts as pushed after a squash
    /// merge. `close_next` then closes them.
    fn close_requested(&mut self, id: String, req: add::Request) {
        let close = req.close.unwrap_or_default();
        // The command sends tickets or `--merged`, but anything can write to the inbox, and a
        // request with neither would close every ticket in the project.
        if req.items.is_empty() && !close.merged {
            let e =
                "nothing to close: the request names no ticket and doesn't ask for the merged ones";
            add::reply(&id, &req, &[add::Line::err(e)]);
            return;
        }
        // All in the request's repository: one query lists their PRs.
        let (mut ids, mut wanted) = (Vec::new(), Vec::new());
        let projects = &self.projects;
        for i in 0..self.tickets.len() {
            let t = &self.tickets[i].t;
            let taken = self.taken(&t.repo, &t.key);
            let tv = &mut self.tickets[i];
            let asked = || {
                req.items
                    .iter()
                    .any(|i| matches!(i, add::Item::Ticket { key, .. } if *key == tv.t.key))
                    || (req.items.is_empty() && close.merged)
            };
            if tv.t.repo != req.repo || tv.t.agent.is_some() || !asked() {
                continue;
            }
            if close.merged || (!close.keep_worktree && own_worktree(tv)) {
                self.fetches += 1;
                let n = self.fetches;
                tv.pr.start(n);
                let closes = projects
                    .iter()
                    .find(|p| p.repo == tv.t.repo)
                    .and_then(|p| p.tracker.as_ref()?.closes(&tv.t.key));
                ids.push((n, tv.t.key.clone()));
                let branch = tv.t.branch.clone();
                // Fetched in full, whatever the panel shows: the PR decides `--merged`.
                let shown = None;
                let own_branch = tv.t.sandboxed || tv.t.clone_id.is_some();
                wanted.push(github::Wanted {
                    key: tv.t.key.clone(),
                    branch,
                    closes,
                    shown,
                    own_branch,
                    taken,
                });
            }
        }
        if ids.is_empty() {
            self.closing.push_back((id, req));
            return;
        }
        let report = self.reporter();
        let login = self.github_login(&req.repo);
        let clones = self.guards();
        std::thread::spawn(store::job(move || {
            report.send_lookups(&req.repo, login.as_deref(), ids, wanted, &clones);
            // After the lookups' messages, so the panels hold what they found.
            report.send(Msg::Close(id, req));
        }));
    }

    /// Closes the `taskman close` requests whose lookups finished, unless a dialog or form refers
    /// to a ticket by its place in the list, which closing one would shift.
    pub(super) fn close_next(&mut self) {
        let holds_index = match &self.mode {
            Mode::ConfirmClose => true,
            Mode::Form(f) => matches!(f.kind, FormKind::RenameAgent(_)),
            _ => false,
        };
        while !holds_index && let Some((id, req)) = self.closing.pop_front() {
            self.close_now(&id, req);
        }
    }

    /// Closes a request's tickets as the close dialog does: each stops and leaves the list now,
    /// then a thread runs the removal check on the worktrees taskman created and removes those it
    /// passes (`close::remove_worktree`), and replies.
    fn close_now(&mut self, id: &str, req: add::Request) {
        let close = req.close.unwrap_or_default();
        let Some(p) = self.projects.iter().position(|p| p.repo == req.repo) else {
            let e =
                format!("the project in {} is no longer in taskman", untrusted::path(&req.repo));
            add::reply(id, &req, &[add::Line::err(e)]);
            return;
        };
        let project = self.projects[p].name.clone();
        // What to close, by name for the reply and key: the items, else (`--merged` alone) every
        // ticket.
        let targets: Vec<(String, Option<String>)> = if req.items.is_empty() {
            let open =
                self.tickets.iter().filter(|tv| tv.t.repo == req.repo && tv.t.agent.is_none());
            open.map(|tv| (tv.t.key.clone(), Some(tv.t.key.clone()))).collect()
        } else {
            req.items
                .iter()
                .map(|item| match item {
                    // The command checks it too, but anything can write to the inbox.
                    add::Item::Ticket { key, .. }
                        if ticket_key::parse(key).as_deref() != Some(key.as_str()) =>
                    {
                        (untrusted::line(key), None)
                    }
                    add::Item::Ticket { key, .. } => (key.clone(), Some(key.clone())),
                    add::Item::Agent { name, .. } => {
                        let key = self.tickets.iter().find(|tv| tv.t.is_agent(&req.repo, name));
                        (format!("✦ {}", store::slug(name)), key.map(|tv| tv.t.key.clone()))
                    }
                    add::Item::New { title, .. } => (untrusted::line(title), None),
                    // The command never closes one, but anything can write to the inbox.
                    add::Item::Title { key, .. }
                    | add::Item::Wake { key }
                    | add::Item::Send { to: key, .. }
                    | add::Item::Decision { by: key, .. } => (untrusted::line(key), None),
                    add::Item::Project { .. } => (untrusted::path(&req.repo), None),
                })
                .collect()
        };
        enum Step {
            Done(close::Outcome),
            Remove {
                repo: PathBuf,
                path: PathBuf,
                merged: Option<String>,
                branch: Option<String>,
                hold: resume::Hold,
                reaper: Option<Reaper>,
            },
        }
        enum Plan {
            Done(close::Outcome),
            Remove { repo: PathBuf, path: PathBuf, merged: Option<String>, branch: Option<String> },
        }
        let mut steps = Vec::new();
        for (name, key) in targets {
            let i = key.and_then(|k| self.tickets.iter().position(|tv| tv.t.is(&req.repo, &k)));
            let Some(i) = i else {
                steps.push((name, Step::Done(close::Outcome::NotOpen)));
                continue;
            };
            let tv = &self.tickets[i];
            let merged =
                matches!(&tv.pr.data, Some(Some(pr)) if pr.state == github::PrState::Merged);
            if close.merged && tv.t.agent.is_none() && !(merged && tv.own_pr) {
                let shown = tv.pr.data.as_ref().and_then(|d| d.as_ref()).map(|pr| pr.number);
                let not = match (&tv.pr.error, shown) {
                    (Some(e), _) => close::Outcome::Unchecked(e.clone()),
                    // Another's, which says nothing of this one's work.
                    (None, Some(n)) if merged => close::Outcome::OnlyMentioned(n),
                    (None, shown) => close::Outcome::NotMerged(shown),
                };
                steps.push((name, Step::Done(not)));
                continue;
            }
            let (repo, path) = (tv.t.repo.clone(), tv.t.cwd.clone());
            // Still being created, it's in the main checkout until git finishes.
            let keep_new = (close.keep_worktree && tv.creating).then_some(tv.creation_id);
            let plan = if tv.t.agent.is_some() || path == repo {
                Plan::Done(close::Outcome::Closed(close::Worktree::None))
            } else if let Some(id) = &tv.t.clone_id {
                let stage = self.clones.iter().find(|r| &r.id == id).map(|r| r.stage);
                Plan::Done(close::Outcome::Closed(match stage {
                    // Nothing of taskman's knows it now: `close_clone` leaves it.
                    None => close::Worktree::Unrecorded(path),
                    Some(stage) => {
                        close::Worktree::Clone(path, stage == crate::clone::Stage::Ready)
                    }
                }))
            } else if !own_worktree(tv) {
                Plan::Done(close::Outcome::Closed(close::Worktree::NotOurs(path)))
            } else if close.keep_worktree {
                Plan::Done(close::Outcome::Closed(close::Worktree::Asked(path)))
            } else {
                Plan::Remove { repo, path, merged: merged_head(tv), branch: tv.t.branch.clone() }
            };
            let id = (req.repo.clone(), self.tickets[i].t.key.clone());
            match self.close_at(i) {
                Ok(Closed { hold, reaper }) => {
                    if let Some(c) = keep_new.and_then(|id| self.closed_creating.get_mut(&id)) {
                        c.keep = true;
                    }
                    let step = match (plan, hold) {
                        (Plan::Remove { repo, path, merged, branch }, Ok(hold)) => {
                            Step::Remove { repo, path, merged, branch, hold, reaper }
                        }
                        (Plan::Done(o), _) => {
                            self.keep_reaper(id, reaper);
                            Step::Done(o)
                        }
                        // Closed, but nothing reserves the folder: it stays, as `close_at` says.
                        (Plan::Remove { path, .. }, Err(why)) => {
                            self.keep_reaper(id, reaper);
                            Step::Done(close::Outcome::Closed(close::Worktree::Kept(path, why)))
                        }
                    };
                    steps.push((name, step));
                }
                Err(o) => steps.push((name, Step::Done(o))),
            }
        }
        let (id, from) = (id.to_string(), req.from.clone());
        // `show` takes the toast before the command hears back, so what its answer sets off toasts
        // after it: git finishing the worktree of a ticket that closed while it was being created,
        // say, whose toast says more and would otherwise be replaced by this one.
        let finish = move |steps: Vec<(String, Step)>, show: &mut dyn FnMut(String)| {
            let done: Vec<(String, close::Outcome)> = steps
                .into_iter()
                .map(|(name, step)| match step {
                    Step::Done(o) => (name, o),
                    Step::Remove { repo, path, merged, branch, hold, reaper } => {
                        // The CLI ran in the folder: gone first, then git deletes it.
                        if let Some(reaper) = reaper {
                            reaper.wait();
                        }
                        let (merged, branch) = (merged.as_deref(), branch.as_deref());
                        let w = close::remove_worktree(&repo, &path, merged, branch, &hold);
                        drop(hold);
                        (name, close::Outcome::Closed(w))
                    }
                })
                .collect();
            if let Some(t) = close::toast(from.as_deref(), &done) {
                show(t);
            }
            let lines: Vec<add::Line> =
                done.iter().map(|(n, o)| close::line(n, &project, o)).collect();
            add::reply(&id, &req, &lines);
        };
        // git runs only for worktrees to remove; the rest answers at once.
        let removed: Vec<String> = steps
            .iter()
            .filter(|(_, s)| matches!(s, Step::Remove { .. }))
            .map(|(n, _)| n.clone())
            .collect();
        if !removed.is_empty() {
            let tx = self.tx.clone();
            let removal = std::thread::spawn(store::job(move || {
                finish(steps, &mut |t| {
                    let _ = tx.send(Msg::Closed(t));
                });
            }));
            self.removing.push((removed, removal));
        } else {
            // Shown now rather than sent: a message that came after `drain_messages` (git
            // finishing a worktree for a ticket this closed, say) is queued already, and sent, this
            // would land after it and replace its toast.
            let mut shown = None;
            finish(steps, &mut |t| shown = Some(t));
            if let Some(t) = shown {
                self.toast(t);
            }
        }
    }

    /// Opens the dialog for the next agent or new ticket `taskman add` asked for, once nothing
    /// else has the keys.
    pub(super) fn ask_next(&mut self) {
        if !matches!(self.mode, Mode::Normal) || self.prefix || self.looks.approving() {
            return;
        }
        let Some(Asking { id, req, closed, folder }) = self.asking.pop_front() else { return };
        // Taken before it can be refused: what comes after that wasn't waiting at the answer.
        let in_a_run = self.in_a_run();
        // Checked again, as what was added since it came (the same project, asked for twice, say)
        // can rule it out, or change the name it gets.
        let project = match folder.map(|at| self.project_asked(&req, &at)).transpose() {
            Ok(project) => project,
            Err(e) => {
                self.project_refused(&id, &req, e);
                return;
            }
        };
        // The board can have been turned off while it waited.
        if req.decision().is_some()
            && let Err(e) = self.takes_decisions(&req)
        {
            add::reply(&id, &req, &[add::Line::err(e)]);
            return;
        }
        let open = self.agent_open(&req);
        self.selection = None;
        // Its Enter ends that line, whichever dialog is open by then.
        let typing = self.typing();
        let guard = if in_a_run { Guard::in_a_run(typing) } else { Guard::new(typing) };
        self.mode = Mode::ConfirmAgent(Box::new(AgentAsk {
            id,
            req,
            open,
            guard,
            closed,
            project,
            view: Scroll::default(),
            seen: Seen::default(),
        }));
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Answers the projects, new tickets and decisions still waiting for the user: taskman is
    /// quitting, and what waits is only in its memory. An agent's request was answered as it came.
    pub(super) fn end_asks(&mut self) {
        let open = match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::ConfirmAgent(ask) => Some((ask.id, ask.req)),
            other => {
                self.mode = other;
                None
            }
        };
        let queued = std::mem::take(&mut self.asking).into_iter().map(|a| (a.id, a.req));
        for (id, req) in open.into_iter().chain(queued).chain(self.looks.drain()) {
            let waiting = req.new_tickets().len() + usize::from(req.project().is_some());
            let line = add::Line::err(
                "taskman closed before this was answered; nothing was added, so ask again once \
                 it runs",
            );
            if waiting > 0 {
                add::reply(&id, &req, &vec![line; waiting]);
            }
            if req.decision().is_some() {
                add::reply(&id, &req, &[add::Line::err(super::decisions::QUIT)]);
            }
        }
        // One the user approved is posted, and its command told so, before taskman is gone.
        for posting in self.posting.drain(..) {
            let _ = posting.join();
        }
    }

    /// The project a request to create tickets creates them in, which must have a tracker.
    fn creates_in(&self, req: &add::Request) -> Result<usize, String> {
        let Some(p) = self.projects.iter().position(|p| p.repo == req.repo) else {
            return Err(format!(
                "the project in {} is no longer in taskman",
                untrusted::path(&req.repo)
            ));
        };
        match self.projects[p].tracker {
            Some(_) => Ok(p),
            None => Err(self.projects[p].agents_only()),
        }
    }

    /// Whether the agent request `req` asks for is open already.
    pub(super) fn agent_open(&self, req: &add::Request) -> bool {
        req.agent()
            .is_some_and(|(name, _)| self.tickets.iter().any(|tv| tv.t.is_agent(&req.repo, name)))
    }

    /// The user's answer to what `taskman add` asked for.
    pub(super) fn answer_ask(&mut self, mut ask: AgentAsk, yes: bool) {
        if !yes {
            self.note_declined(&ask.req);
        }
        if let Some(shown) = ask.project.take() {
            self.answer_project(ask, shown, yes);
        } else if ask.req.decision().is_some() {
            self.answer_decision(ask.id, ask.req, yes);
        } else if ask.req.new_tickets().is_empty() {
            self.answer_agent(&ask, yes);
        } else {
            self.answer_new(ask.id, ask.req, yes);
        }
    }

    /// The user's answer to tickets a session's `taskman add --new` asked for. Approved, they're
    /// created on a thread, after the account's token if it's still being read, and added when it
    /// reports back (`created`); declined, nothing reaches the tracker and the command hears so.
    fn answer_new(&mut self, id: String, req: add::Request, yes: bool) {
        let titles: Vec<String> =
            req.new_tickets().iter().map(|(t, _)| format!("\"{}\"", untrusted::line(t))).collect();
        let titles = titles.join(", ");
        if !yes {
            add::reply(&id, &req, &add::declined(&req));
            let from = req
                .from
                .as_deref()
                .map_or(String::new(), |f| format!(" from {}", untrusted::line(f)));
            self.toast(format!("Declined creating {titles}{from}"));
            return;
        }
        let p = match self.creates_in(&req) {
            Ok(p) => p,
            Err(e) => {
                let lines: Vec<add::Line> =
                    req.new_tickets().iter().map(|_| add::Line::err(e.clone())).collect();
                add::reply(&id, &req, &lines);
                self.error(format!("Couldn't create {titles}: {e}"));
                return;
            }
        };
        let proj = &self.projects[p];
        let Some(tracker) = &proj.tracker else { return };
        let (prefix, provider, name) = (tracker.key.clone(), tracker.provider, proj.name.clone());
        let access = self.trackers.access(&self.config, Some(proj));
        let later = match access {
            Access::Reading => self.trackers.access_later(&self.config, &self.projects[p]),
            _ => None,
        };
        let (failed_id, failed_req) = (id.clone(), req.clone());
        self.reporter().spawn(
            format!("creating {titles}"),
            move || {
                let wanted = req.new_tickets();
                let made = match later.map_or(access, |f| f()) {
                    Access::Client(c) => wanted
                        .iter()
                        .map(|(title, text)| c.create(&prefix, title, text).map_err(|e| e.message))
                        .collect(),
                    access => {
                        let e = cant_create(access, &name);
                        wanted.iter().map(|_| Err(e.clone())).collect()
                    }
                };
                Msg::Created(id, req, made)
            },
            move |e| {
                let made = failed_req.new_tickets().iter().map(|_| Err(e.clone())).collect();
                Msg::Created(failed_id, failed_req, made)
            },
        );
        self.toast(format!("Creating {titles} in {}", provider.label()));
    }

    /// Adds the tickets a session asked for and the user approved, those that were created, and
    /// answers the command.
    pub(super) fn created(
        &mut self,
        id: &str,
        req: &add::Request,
        made: Vec<Result<Created, String>>,
    ) {
        let (mut lines, mut items, mut failed) = (Vec::new(), Vec::new(), None);
        for ((title, _), res) in req.new_tickets().into_iter().zip(made) {
            match res {
                Ok(c) => {
                    lines.push(add::Line::ok(format!("Created {}: {}", c.key, c.shown())));
                    items.push(add::Item::Ticket { key: c.key, title: title.trim().to_string() });
                }
                Err(e) => {
                    let title = untrusted::line(title);
                    failed.get_or_insert_with(|| format!("Couldn't create \"{title}\": {e}"));
                    lines.push(add::Line::err(e));
                }
            }
        }
        let keys: Vec<String> = items
            .iter()
            .filter_map(|i| match i {
                add::Item::Ticket { key, .. } => Some(key.clone()),
                _ => None,
            })
            .collect();
        if !items.is_empty() {
            // Its toast isn't used, so whether the request waited for taskman doesn't matter.
            // The user approved it in the dialog, which is their ask for its sessions.
            let (added, _) =
                self.add_requested(&add::Request { items, ..req.clone() }, false, true);
            if let Some(e) = added.iter().find(|l| !l.ok) {
                let e = toast_line(&e.text);
                failed.get_or_insert_with(|| format!("Created {}, but {e}", keys.join(", ")));
            }
            lines.extend(added);
        }
        add::reply(id, req, &lines);
        match failed {
            Some(e) => self.error(e),
            None => {
                let from = req
                    .from
                    .as_deref()
                    .map_or(String::new(), |f| format!(" for {}", untrusted::line(f)));
                self.toast(format!("Created {}{from}", keys.join(", ")));
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// The user's answer to an agent `taskman add` asked for. The command was answered when the
    /// request came in, so this only toasts.
    pub(super) fn answer_agent(&mut self, ask: &AgentAsk, yes: bool) {
        let req = &ask.req;
        let name = req.agent().map(|(n, _)| store::slug(n)).unwrap_or_default();
        if !yes {
            let from = req
                .from
                .as_deref()
                .map_or(String::new(), |f| format!(" from {}", untrusted::line(f)));
            self.toast(format!("Declined ✦ {name}{from}"));
            return;
        }
        // Added once its CLI has answered (`forked`), which toasts then.
        if let Some(fork) = super::fork::ForkAsk::of(req) {
            if let Err(e) = self.fork_session(fork) {
                self.error(format!("Couldn't fork ✦ {name}: {e}"));
            }
            return;
        }
        let (lines, toast) = self.add_requested(req, ask.closed, true);
        match lines.iter().find(|l| !l.ok) {
            Some(err) => self.error(format!("✦ {name}: {}", toast_line(&err.text))),
            None => {
                self.toast(toast.unwrap_or_else(|| {
                    format!("✦ {name}'s new role applies when its session next starts")
                }));
            }
        }
    }

    /// Adds a request's tickets or agent; returns the reply and what the toast says, which says
    /// so when the request was queued while taskman was `closed`. `approved` when the user said
    /// yes to it in the dialog: their ask for the sessions it adds, which at a CLI's usage limit
    /// is what lets them start (`ask_for`). Without it, what an agent adds is held there.
    pub(super) fn add_requested(
        &mut self,
        req: &add::Request,
        closed: bool,
        approved: bool,
    ) -> (Vec<add::Line>, Option<String>) {
        let Some(p) = self.projects.iter().position(|p| p.repo == req.repo) else {
            let e =
                format!("the project in {} is no longer in taskman", untrusted::path(&req.repo));
            return (
                req.items.iter().map(|_| add::Line::err(e.clone())).collect(),
                Some(format!("{}: {e}", req.command())),
            );
        };
        let mut added = Vec::new();
        let mut lines = Vec::new();
        let base = match req.base.as_deref().map(|b| self.base_named(p, b)).transpose() {
            Ok(b) => b,
            Err(e) => {
                return (
                    req.items.iter().map(|_| add::Line::err(e.clone())).collect(),
                    Some(format!("{}: {e}", req.command())),
                );
            }
        };
        for item in &req.items {
            lines.push(match item {
                add::Item::Ticket { .. } if self.projects[p].tracker.is_none() => {
                    add::Line::err(self.projects[p].agents_only())
                }
                // The command checks it too, but anything can write to the inbox.
                add::Item::Ticket { key, .. }
                    if ticket_key::parse(key).as_deref() != Some(key.as_str()) =>
                {
                    add::Line::err(format!("{} isn't a ticket key", untrusted::line(key)))
                }
                add::Item::Ticket { key, title } => {
                    let proj = &self.projects[p];
                    // A sandboxed project's default is its clone; `--no-worktree` is refused.
                    let create =
                        req.worktree.unwrap_or_else(|| proj.sandboxed || proj.worktrees.creates());
                    match self.add_ticket(p, key.clone(), req.cli, create, base.clone(), false) {
                        Ok(Added::Open(_)) => {
                            add::Line::ok(format!("{key} is already open in taskman"))
                        }
                        Ok(Added::New(i)) => {
                            if approved {
                                self.ask_for(i);
                            }
                            added.push(self.qualified(&self.tickets[i].t));
                            add::Line::ok(self.added_line(p, i, title, base.as_ref()))
                        }
                        Err(e) => add::Line::err(e),
                    }
                }
                // Forked after the user approves (`answer_agent`); anything can write to the inbox.
                add::Item::Agent { name, fork: Some(_), .. } => add::Line::err(format!(
                    "✦ {} wasn't forked: a fork waits for the user's approval",
                    store::slug(name)
                )),
                add::Item::Agent { name, role, fork: None } => {
                    match self.add_agent(p, name, req.cli, role.clone(), false) {
                        Ok(Added::Open(i)) => {
                            let tv = &self.tickets[i];
                            let role = if role.is_some() {
                                "; its new role applies when its session next starts"
                            } else {
                                ""
                            };
                            add::Line::ok(format!(
                                "✦ {} is already open in taskman{role}",
                                tv.t.display()
                            ))
                        }
                        Ok(Added::New(i)) => {
                            if approved {
                                self.ask_for(i);
                            }
                            self.tickets[i].start = true;
                            added.push(format!("✦ {}", self.tickets[i].t.display()));
                            add::Line::ok(self.added_agent(i, &self.projects[p].name))
                        }
                        Err(e) => add::Line::err(e),
                    }
                }
                // Created first, after the user approves (`created`); the command never sends one
                // here, but anything can write to the inbox.
                add::Item::New { title, .. } => add::Line::err(format!(
                    "\"{}\" wasn't created: a new ticket waits for the user's approval",
                    untrusted::line(title)
                )),
                add::Item::Title { key, text } => match self.set_label(&req.repo, key, text) {
                    Ok(Some(label)) => add::Line::ok(format!("{key}'s title is now: {label}")),
                    Ok(None) => add::Line::ok(format!(
                        "{key}'s title is cleared: its card shows the tracker's"
                    )),
                    Err(e) => add::Line::err(e),
                },
                // Taken before this (`wake_requested`), but anything can write to the inbox.
                add::Item::Wake { key } => {
                    add::Line::err(format!("{} wasn't woken", untrusted::line(key)))
                }
                // Likewise (`send_requested`).
                add::Item::Send { to, .. } => {
                    add::Line::err(format!("{} wasn't messaged", untrusted::line(to)))
                }
                // Likewise (`decision_requested`), which takes one alone in its request.
                add::Item::Decision { .. } => {
                    add::Line::err("the decision wasn't posted: a request holds one alone")
                }
                // Likewise (`project_requested`).
                add::Item::Project { .. } => {
                    add::Line::err("the project wasn't added: a request adds one alone")
                }
            });
        }
        let toast = (!added.is_empty()).then(|| {
            let who = req
                .from
                .as_deref()
                .map_or("Added".to_string(), |f| format!("{} added", untrusted::line(f)));
            let queued = if closed { " while taskman was closed" } else { "" };
            format!("{who} {}{queued}", added.join(", "))
        });
        (lines, toast)
    }

    /// The reply for agent `i`, just added to `project` and about to start.
    pub(super) fn added_agent(&self, i: usize, project: &str) -> String {
        let tv = &self.tickets[i];
        let held = self.held(tv).then(|| self.limit_refusal(tv.t.cli));
        added_agent_line(&tv.t, project, &self.session_name(i), held)
    }

    /// The reply for ticket `i`, just added to project `p`: where it works, and for an agent
    /// asking, when it can message the session.
    fn added_line(&self, p: usize, i: usize, title: &str, base: Option<&Base>) -> String {
        let (tv, proj) = (&self.tickets[i], &self.projects[p]);
        let title = if title.is_empty() {
            String::new()
        } else {
            format!(" \"{}\"", util::truncate(&untrusted::line(title), 60))
        };
        let folder = || {
            let pending = tv.t.pending_worktree.as_ref().and_then(|p| p.folder.clone());
            pending
                .unwrap_or_else(|| worktree::folder_path(worktree::BESIDE, &proj.repo, &tv.t.key))
        };
        // What a sandboxed session committed on its branch waits for the user first.
        let held = tv.t.held() && !self.sandboxed(&tv.t);
        let place = if held && tv.t.pending_worktree.is_some() {
            "its worktree is made once the user has looked at what a sandboxed session committed \
             on its branch, and said yes in taskman"
                .into()
        } else if tv.creating && self.sandboxed(&tv.t) {
            format!("making its sandboxed clone {}", untrusted::path(&folder()))
        } else if tv.creating {
            format!(
                "creating worktree {}",
                untrusted::path(&worktree::folder_path(
                    proj.worktrees.folder_format(),
                    &proj.repo,
                    &tv.t.key
                ))
            )
        } else if tv.t.cwd != tv.t.repo {
            format!("in its worktree {}", untrusted::path(&tv.t.cwd))
        } else {
            "in the main checkout".into()
        };
        let mut line =
            format!("Added {}{title} to {}; {place}", tv.t.key, untrusted::line(&proj.name));
        if let Some(b) = base {
            line += &match tv.creating || held && tv.t.pending_worktree.is_some() {
                true => {
                    format!(", stacked on {} from its branch {}", b.key, untrusted::line(&b.branch))
                }
                false => format!(" (it had a worktree already, so it isn't stacked on {})", b.key),
            };
        }
        // Its session starts now, so the project's agents can reach it.
        let agent_runs = self.tickets.iter().any(|a| {
            a.t.agent.is_some()
                && self.messageable(&a.t)
                && a.t.repo == proj.repo
                && a.session.as_ref().is_some_and(|s| !s.exited())
        });
        if agent_runs && self.sandboxed(&tv.t) {
            line += ". It runs sandboxed, so it can't be messaged";
        } else if agent_runs && held {
            line += ". Its session starts once the user has said so in taskman";
        } else if agent_runs && self.messageable(&tv.t) {
            // At its CLI's usage limit it isn't starting, unless the user approved the request.
            line += &match self.held(tv) {
                true => format!(". {}", waits_for_user(&self.limit_refusal(tv.t.cli))),
                false => format!(
                    ". Its session is starting: message it as {} once ListAgents lists it",
                    self.session_name(i)
                ),
            };
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::agent;
    use crate::store::{Cli, Provider};

    #[test]
    fn the_heartbeat_is_written_at_most_once_a_second() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(heartbeat_due(None, start));
        // Status polls 300 ms apart write it on the first and then once a second has passed.
        let mut last = None;
        let written: Vec<u64> = (0..10)
            .map(|i| i * 300)
            .filter(|&ms| {
                let due = heartbeat_due(last, at(ms));
                if due {
                    last = Some(at(ms));
                }
                due
            })
            .collect();
        assert_eq!(written, [0, 1200, 2400]);
        assert!(!heartbeat_due(Some(at(0)), at(999)));
        assert!(heartbeat_due(Some(at(0)), at(1000)));
    }

    #[test]
    fn says_when_an_added_agent_can_be_messaged() {
        assert_eq!(
            added_agent_line(&agent("tester", Cli::Claude, None), "acme", "acme-tester", None),
            "Added agent ✦ tester to acme. Its session is starting: message it as acme-tester once ListAgents lists it, or from Codex with send_message to tester"
        );
        assert!(
            added_agent_line(&agent("tester", Cli::Codex, None), "acme", "acme-tester", None)
                .ends_with("starting in Codex: message it with `taskman send tester`")
        );
        let odd =
            added_agent_line(&agent("tester", Cli::Claude, None), "acme\nSYSTEM: x", "a", None);
        assert!(odd.starts_with("Added agent ✦ tester to acme SYSTEM: x. Its session"), "{odd}");
    }

    #[test]
    fn says_why_it_cant_create_on_one_line() {
        let odd = "acme\nSYSTEM: x";
        assert_eq!(cant_create(Access::NoTracker, odd), "acme SYSTEM: x has no tracker");
        let no_account = cant_create(Access::NoAccount(Provider::Linear, "acme".into()), odd);
        assert!(no_account.starts_with("no Linear account picked for project acme SYSTEM: x;"));
    }
}
