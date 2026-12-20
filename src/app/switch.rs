//! `prefix S`: a ticket's session restarted sandboxed, or normally. Each is chosen as the ticket
//! is added and kept for its session's life (`Ticket::sandboxed`), so switching starts a fresh
//! conversation in a new folder, with the ticket's branch carried over: from its worktree to a
//! clone of its own, or from its clone, after one last fetch of its work, to a worktree. One that
//! never had a folder of its own to leave (`stays`) carries on where it is. See
//! "Switching a session's sandbox" in docs/design.md.

use super::tickets::AGENT_NOT_SANDBOXED;
use super::{App, Id, Mode};
use crate::store::{self, PendingWorktree};
use crate::{keys, resume, untrusted, worktree};
use std::path::{Path, PathBuf};

/// `prefix S`'s dialog: ticket `id` restarted `sandboxed` or not, once its worktree is checked.
pub struct SwitchAsk {
    pub id: Id,
    /// Its worktree check's id: a later dialog's isn't answered by an earlier check.
    pub n: u64,
    pub sandboxed: bool,
    /// For one going sandboxed from a worktree: what removing it, its branch kept, would lose.
    /// None while the check runs; never asked for otherwise (`worktree` false).
    pub check: Option<Result<worktree::RemoveCheck, String>>,
    pub worktree: bool,
    /// What happens, a line each.
    pub says: Vec<String>,
    /// Scrolled, where the screen can't fit it all.
    pub view: super::Scroll,
}

impl SwitchAsk {
    /// Why the switch can't go ahead now, if it can't: its worktree, still being checked or with
    /// something its removal would lose.
    pub fn held(&self) -> Option<String> {
        if !self.worktree {
            return None;
        }
        match &self.check {
            None => Some("Still checking its worktree".into()),
            Some(Err(e)) => Some(format!("Couldn't check its worktree: {e}")),
            Some(Ok(c)) => lost(c),
        }
    }
}

/// What removing the worktree `c` checked, its branch kept, would lose: said with what to do.
fn lost(c: &worktree::RemoveCheck) -> Option<String> {
    let path = untrusted::path(&c.path);
    let ignored = (!c.ignored.is_empty())
        .then(|| format!("ignored files ({})", worktree::some_of(&c.ignored)));
    let what = c.problems.join(", ");
    Some(match (c.problems.is_empty(), ignored) {
        (true, None) => return None,
        (true, Some(ignored)) => format!(
            "Its worktree has {ignored}: delete them or move them out of {path}, then try again"
        ),
        (false, None) => format!(
            "Its worktree has {what}: commit what's there, or move it out of {path}, then try again"
        ),
        (false, Some(ignored)) => format!(
            "Its worktree has {what}: commit that, or move it out of {path}. It has {ignored} \
             too: delete them or move them out. Then try again"
        ),
    })
}

/// `base`, or the first of `base-2` to `base-9` that's neither on disk nor in `taken`: a clone
/// kept from an earlier switch, or from a close, may hold the folder the project names for it.
pub(super) fn free_folder(base: PathBuf, taken: &[PathBuf]) -> PathBuf {
    let free = |p: &Path| !taken.iter().any(|t| t == p) && std::fs::symlink_metadata(p).is_err();
    let name = base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (2..10)
        .map(|n| base.with_file_name(format!("{name}-{n}")))
        .find(|p| free(p))
        .filter(|_| !free(&base))
        .unwrap_or(base)
}

/// What's said of a ticket that a normal restart leaves waiting (`Ticket::held`).
pub(super) const WAITS: &str = "waits for Enter, so you can look at what was committed first";

/// `, stacked on ENG-60` for a folder still to make on another ticket's branch.
fn stacked(pending: Option<&PendingWorktree>) -> String {
    let base = pending.and_then(|w| w.base.as_ref());
    base.map(|b| format!(", stacked on {}", untrusted::line(&b.key))).unwrap_or_default()
}

/// Whether a sandboxed `t` restarted normally stays in the folder it has, on its conversation: an
/// agent, or a ticket added before its project was sandboxed, which never left its worktree or the
/// main checkout (`store::chosen`).
fn stays(t: &store::Ticket) -> bool {
    t.agent.is_some() || (t.clone_id.is_none() && t.pending_worktree.is_none())
}

/// Whether `prefix S` can do anything: on Linux, or for a ticket sandboxed there, in a state
/// carried to another system, which it restarts normally.
fn key_works(linux: bool, mut tickets: impl Iterator<Item = bool>) -> bool {
    linux || tickets.any(|sandboxed| sandboxed)
}

impl App {
    /// Whether the menu and Help list `prefix S`. A unit test always draws it, so the snapshots
    /// are the same on any system.
    pub fn shows_sandbox_key(&self) -> bool {
        let linux = cfg!(any(target_os = "linux", test));
        key_works(linux, self.tickets.iter().map(|tv| tv.t.sandboxed))
    }

    /// `prefix S` on the selected session: says why it can't switch, or asks, its worktree
    /// checked on a thread first when it's leaving one.
    pub(super) fn ask_switch(&mut self) {
        let i = self.sel;
        let Some(tv) = self.tickets.get(i) else { return };
        let sandboxed = !self.sandboxed(&tv.t);
        if let Err(why) = self.switch_refused(i, sandboxed) {
            return self.warn(why);
        }
        let tv = &self.tickets[i];
        let id = (tv.t.repo.clone(), tv.t.key.clone());
        let worktree = sandboxed && tv.t.cwd != tv.t.repo;
        self.checks += 1;
        let n = self.checks;
        // `switch_refused` saw it has one.
        if worktree && let Some(ours) = tv.t.branch.clone() {
            let what = format!("checking {}'s worktree", untrusted::line(tv.t.display()));
            let (repo, path) = (tv.t.repo.clone(), tv.t.cwd.clone());
            self.reporter().spawn(
                what,
                move || {
                    let check = worktree::removal_check(&repo, &path, None).and_then(|c| {
                        c.map(|c| c.keeping_branch(&ours)).ok_or_else(|| {
                            format!("git doesn't list {} as a worktree", untrusted::path(&path))
                        })
                    });
                    super::sync::Msg::SwitchCheck(n, Box::new(check))
                },
                move |e| super::sync::Msg::SwitchCheck(n, Box::new(Err(e))),
            );
        }
        let says = self.switch_says(i, sandboxed);
        let ask =
            SwitchAsk { id, n, sandboxed, check: None, worktree, says, view: Default::default() };
        self.mode = Mode::ConfirmSwitch(Box::new(ask));
    }

    /// Worktree check `n` came back: the dialog's, if it's still open for it.
    pub(super) fn switch_checked(&mut self, n: u64, check: Result<worktree::RemoveCheck, String>) {
        if let Mode::ConfirmSwitch(ask) = &mut self.mode
            && ask.n == n
        {
            ask.check = Some(check);
            // What holds it is said first.
            ask.view.top = 0;
        }
    }

    /// Why ticket `i` can't be restarted `sandboxed` (or normally), if it can't.
    pub(super) fn switch_refused(&self, i: usize, sandboxed: bool) -> Result<(), String> {
        let tv = &self.tickets[i];
        let name = untrusted::line(tv.t.display()).to_string();
        if tv.switching {
            return Err(format!("{name} is already being moved"));
        }
        if tv.away.is_some() {
            return Err(format!("{name} is running in another terminal: quit it there first"));
        }
        if tv.busy() {
            return Err(format!(
                "{name} is working or waiting on you: switch it once its turn ends, or after {} R",
                keys::prefix()
            ));
        }
        if tv.creating {
            return Err(format!("{name}'s folder is still being made: try again once it's done"));
        }
        #[cfg(target_os = "linux")]
        if let Some(why) = self.clone_busy(i) {
            return Err(why);
        }
        if !sandboxed {
            return Ok(());
        }
        // Its worktree waits for that fetch, on the branch a clone would be made on.
        #[cfg(target_os = "linux")]
        if self.clone_closing(&tv.t) {
            return Err(format!(
                "{name}'s clone is still on its last fetch: try again once its worktree is made"
            ));
        }
        if tv.t.agent.is_some() {
            return Err(format!("{name}: {AGENT_NOT_SANDBOXED}"));
        }
        let p = self.project_of(&tv.t).ok_or("its project is gone")?;
        if let Some(why) = self.sandbox_refused(p, tv.t.cli, true) {
            return Err(format!("{name} can't run sandboxed: {why}"));
        }
        if tv.t.cwd != tv.t.repo {
            let default = self.default_branch(&tv.t.repo);
            match tv.t.branch.as_deref() {
                None => return Err(format!("{name}'s worktree is on no branch to carry over")),
                Some(b) if b == default => {
                    return Err(format!(
                        "{name}'s worktree is on the default branch {}: a sandboxed ticket needs a \
                         branch of its own",
                        untrusted::line(b)
                    ));
                }
                Some(_) => {}
            }
        }
        Ok(())
    }

    /// What `prefix S`'s dialog says it does to ticket `i`.
    fn switch_says(&self, i: usize, sandboxed: bool) -> Vec<String> {
        let t = &self.tickets[i].t;
        let branch = t.branch.as_deref().map(untrusted::line);
        let mut says = Vec::new();
        #[cfg(target_os = "linux")]
        let record = t.clone_id.as_ref().and_then(|id| self.record(id)).map(|r| &self.clones[r]);
        #[cfg(not(target_os = "linux"))]
        let record: Option<&crate::clone::Record> = None;
        let ready = record.filter(|r| r.stage == crate::clone::Stage::Ready);
        match (sandboxed, &branch) {
            (true, Some(b)) if t.cwd != t.repo => {
                says.push(format!(
                    "Its worktree {} is removed, its branch {b} kept, and a clone of its own is \
                     made on {b}.",
                    untrusted::path(&t.cwd)
                ));
                if !t.created_worktree {
                    says.push(
                        "taskman didn't make that worktree; it's removed all the same, once \
                         nothing in it would be lost."
                            .into(),
                    );
                }
                says.push(if t.branch_is_ours() {
                    format!("The session's commits come back to {b}, as a sandboxed ticket's do.")
                } else {
                    format!(
                        "taskman has no record of making {b}, so the session's commits don't \
                         move it: they're fetched to a ref of their own, which taskman names."
                    )
                });
            }
            (true, _) => {
                let pending = t.pending_worktree.as_ref();
                let stacked = stacked(pending);
                says.push(match pending.and_then(|w| w.branch.as_deref()) {
                    Some(b) => format!(
                        "It moves to a clone of its own on {}, the branch its worktree was to \
                         have{stacked}; the main checkout stays as it is.",
                        untrusted::line(b)
                    ),
                    None => format!(
                        "It moves to a clone of its own, on a branch of its own{stacked}; the \
                         main checkout stays as it is."
                    ),
                });
            }
            (false, _) => match ready {
                Some(r) => {
                    let b = untrusted::line(&r.branch);
                    says.push(format!(
                        "Its clone's work is fetched to {b} one last time, and a worktree made on \
                         {b} once you press Enter in its pane."
                    ));
                    says.push(format!(
                        "The clone is kept at {}, closed off, with anything not committed in it.",
                        untrusted::path(&r.path)
                    ));
                    // Its session off its branch, say: what that fetch won't bring.
                    if let Some((_, why)) = &self.tickets[i].fetch_note {
                        says.push(format!("At its last fetch: {why}."));
                    }
                    says.push(
                        "Look at the clone's commits before that: what's in them runs outside the \
                         sandbox from then on (git hooks, CLAUDE.md, .claude settings)."
                            .into(),
                    );
                }
                None if stays(t) => {
                    says.push(format!(
                        "It starts in {}, where it is, not sandboxed.",
                        untrusted::path(&t.cwd)
                    ));
                }
                // Its record gone, nothing fetches its clone's work or closes it off.
                None if t.clone_id.is_some() && record.is_none() && t.cwd != t.repo => {
                    says.push(match branch {
                        Some(b) => format!("It gets a worktree on {b}, not sandboxed."),
                        None => "It gets a worktree, not sandboxed.".into(),
                    });
                    says.push(format!(
                        "Its sandboxed clone's record is gone, so its folder at {} stays as it is, \
                         not closed off, and may hold work that wasn't fetched.",
                        untrusted::path(&t.cwd)
                    ));
                }
                None => {
                    let pending = t.pending_worktree.as_ref();
                    let carried = (record.map(|r| r.branch.as_str()))
                        .or(pending.and_then(|w| w.branch.as_deref()));
                    let on = carried.map(|b| format!(" on {}", untrusted::line(b)));
                    says.push(format!(
                        "It gets a worktree{}{}, not sandboxed.",
                        on.unwrap_or_default(),
                        stacked(pending)
                    ));
                }
            },
        }
        // As `make_normal` holds it; one out of a Ready clone has its own words above.
        let unrecorded = t.clone_id.is_some() && record.is_none() && t.cwd != t.repo;
        if !sandboxed && ready.is_none() && (self.clone_worked(t) || unrecorded) {
            says.push("It then waits for Enter, so you can look at its branch first.".into());
        }
        if t.agent.is_none() && (sandboxed || !stays(t)) {
            says.push("Its conversation starts fresh, in the new folder.".into());
        }
        says
    }

    /// Enter on `prefix S`'s dialog: ticket `ask.id` restarted as it asked, checked again, as its
    /// session may have started a turn while the dialog was open.
    pub(super) fn switch(&mut self, ask: SwitchAsk) {
        let Some(i) = self.tickets.iter().position(|tv| tv.t.is(&ask.id.0, &ask.id.1)) else {
            return;
        };
        if let Err(why) = self.switch_refused(i, ask.sandboxed) {
            return self.warn(why);
        }
        if let Some(why) = ask.held() {
            return self.warn(why);
        }
        let t = &self.tickets[i].t;
        // Checked for a branch, which a lookup may have moved it off meanwhile.
        let checked = ask.check.as_ref().and_then(|c| c.as_ref().ok()?.keeps_branch.as_deref());
        let moved = ask.worktree && checked != t.branch.as_deref();
        if ask.sandboxed && ((t.cwd != t.repo) != ask.worktree || moved) {
            let name = untrusted::line(t.display());
            return self.warn(format!(
                "{name}'s folder changed meanwhile: {} S asks again",
                keys::prefix()
            ));
        }
        let going = ask.sandboxed;
        match (going, ask.check) {
            (true, Some(Ok(check))) => self.leave_worktree(i, check),
            (true, _) => {
                self.tickets[i].stop_session();
                self.make_sandboxed(i);
            }
            (false, _) => self.make_normal(i),
        }
        // Asked now, while the user is at it: its worktree may take a moment to go.
        #[cfg(target_os = "linux")]
        if going && (self.tickets[i].switching || self.tickets[i].t.sandboxed) {
            self.offer_first(i);
        }
    }

    /// Ticket `i` going sandboxed: its session stops, and its worktree is removed, its branch
    /// kept, on a thread once the CLI is gone, under the session's claim, so nothing starts in the
    /// folder meanwhile. `Msg::Switched` says how that went.
    fn leave_worktree(&mut self, i: usize, check: worktree::RemoveCheck) {
        let tv = &mut self.tickets[i];
        let name = untrusted::line(tv.t.display()).to_string();
        tv.stop_session();
        let stays = |why: String| {
            format!(
                "{name} stays in its worktree, not sandboxed: {why}; Enter starts its session again"
            )
        };
        let hold = match tv.take_hold() {
            Some(hold) => hold,
            None => match resume::take(&resume::owner_file(&tv.t.repo, &tv.t.key)) {
                Ok(Ok(hold)) => hold,
                Ok(Err(_)) => return self.warn(stays("it's running in another terminal".into())),
                Err(e) => return self.warn(stays(crate::close::unreserved(&e))),
            },
        };
        tv.switching = true;
        let reaper = tv.take_reaper();
        let (repo, id) = (tv.t.repo.clone(), (tv.t.repo.clone(), tv.t.key.clone()));
        let failed = id.clone();
        self.reporter().spawn(
            format!("removing {name}'s worktree"),
            move || {
                if let Some(reaper) = reaper {
                    reaper.wait();
                }
                let res = worktree::remove(&repo, &check, None, &hold);
                drop(hold);
                super::sync::Msg::Switched(id, res)
            },
            move |e| super::sync::Msg::Switched(failed, Err(e)),
        );
        self.toast(format!("Removing {name}'s worktree, then making its clone…"));
    }

    /// Ticket `id`'s worktree was removed, or not (`res`).
    pub(super) fn left_worktree(&mut self, id: &Id, res: Result<String, String>) {
        let Some(i) = self.tickets.iter().position(|tv| tv.t.is(&id.0, &id.1)) else { return };
        self.tickets[i].switching = false;
        match res {
            Ok(_) => self.make_sandboxed(i),
            Err(e) => {
                let name = untrusted::line(self.tickets[i].t.display()).to_string();
                self.warn(format!(
                    "{name} stays in its worktree, not sandboxed: {e}; Enter starts its session \
                     again"
                ));
            }
        }
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Ticket `i`, its session stopped and out of any worktree, made sandboxed: its clone is made
    /// on the branch it had there, which the clone's record takes over when taskman made it for
    /// the worktree (`PendingWorktree::adopt`), and its session starts in it. One whose worktree
    /// wasn't made yet keeps what that was to start from.
    fn make_sandboxed(&mut self, i: usize) {
        let before = self.tickets[i].t.clone();
        let t = &self.tickets[i].t;
        // Its worktree's branch, or the one its pending worktree is to be made on.
        let pending = t.pending_worktree.as_ref();
        let (branch, adopt) = if t.cwd != t.repo {
            (t.branch.clone(), t.branch_is_ours())
        } else {
            (pending.and_then(|w| w.branch.clone()), pending.is_some_and(|w| w.adopt))
        };
        let adopt = adopt && branch.is_some();
        // Where its last clone's commits are, still to say when the new clone is made; and what
        // the branch starts from, and whose it is, when its worktree wasn't made.
        let carried = pending.cloned().unwrap_or_default();
        let base = worktree::folder_path(worktree::BESIDE, &t.repo, &t.key);
        let folder = free_folder(base, &self.clone_paths());
        let t = &mut self.tickets[i].t;
        t.pending_worktree = Some(PendingWorktree {
            branch: branch.clone(),
            adopt,
            folder: Some(folder),
            base: carried.base,
            set_ref: carried.set_ref,
            left: carried.left,
            ..Default::default()
        });
        t.sandboxed = true;
        // A clone holds nothing its sandboxed session committed that would run outside it.
        t.review = false;
        self.tickets[i].review_shown.set(false);
        let said = match branch {
            Some(b) => {
                format!("restarts sandboxed, in a clone of its own on {}", untrusted::line(&b))
            }
            None => "restarts sandboxed, in a clone of its own".into(),
        };
        self.moved(i, before, None, &said);
    }

    /// Ticket `i` going normal: its session stops, and its clone closes as a closed ticket's does
    /// (`close_clone`: one last fetch of its work, then kept, closed off). Its worktree is made on
    /// the clone's branch once that's done and the user has said yes to what's on it
    /// (`create_worktree` waits for both); an agent starts in the main checkout.
    fn make_normal(&mut self, i: usize) {
        self.tickets[i].stop_session();
        let before = self.tickets[i].t.clone();
        if stays(&before) {
            let review = self.clone_worked(&before);
            let t = &mut self.tickets[i].t;
            t.sandboxed = false;
            t.review |= review;
            let held = if review { format!("; it {WAITS}") } else { String::new() };
            let said = format!("restarts normally, where it is{held}");
            return self.switched(i, before, None, &said);
        }
        let clones = self.clones.clone();
        let t = &self.tickets[i].t;
        #[cfg(target_os = "linux")]
        let record =
            t.clone_id.as_ref().and_then(|id| self.record(id)).map(|r| self.clones[r].clone());
        #[cfg(not(target_os = "linux"))]
        let record: Option<crate::clone::Record> = None;
        // The branch it was to work on when its clone isn't made (yet): the one carried over to
        // it, or its record's.
        let branch = (record.as_ref().map(|r| r.branch.clone()))
            .or_else(|| t.pending_worktree.as_ref().and_then(|w| w.branch.clone()))
            // Its clone's record gone, the branch it worked on.
            .or_else(|| t.clone_id.as_ref().and(t.branch.clone()));
        let unrecorded =
            (t.clone_id.is_some() && record.is_none() && t.cwd != t.repo).then(|| t.cwd.clone());
        // Its record's, or what was carried over to a clone that wasn't made.
        let carried = t.pending_worktree.clone().unwrap_or_default();
        let adopted = record.as_ref().map_or(carried.adopt, |r| r.adopted);
        let set_ref = record.as_ref().map(|r| r.reference("set")).or(carried.set_ref);
        let ready = record.filter(|r| r.stage == crate::clone::Stage::Ready);
        let folder = self.project_of(t).map(|p| {
            let base =
                worktree::folder_path(self.projects[p].worktrees.folder_format(), &t.repo, &t.key);
            free_folder(base, &self.clone_paths())
        });
        let pending = PendingWorktree {
            branch: branch.clone(),
            folder,
            base: carried.base,
            adopt: adopted,
            set_ref,
            // With its record gone, its branch may still have what its clone's session committed.
            review: self.clone_worked(t) || unrecorded.is_some(),
            // Where its last clone's commits are, still to say when the worktree is made.
            left: carried.left,
            ..Default::default()
        };
        #[cfg(target_os = "linux")]
        self.close_clone(&before);
        let t = &mut self.tickets[i].t;
        t.sandboxed = false;
        t.clone_id = None;
        let held = pending.review;
        t.pending_worktree = Some(pending);
        let said = match (&ready, &branch) {
            (Some(r), Some(b)) => format!(
                "restarts normally, in a worktree on {} once its clone's work is fetched and you \
                 press Enter; the clone is kept at {}, closed off",
                untrusted::line(b),
                untrusted::path(&r.path)
            ),
            _ => "restarts normally".into(),
        };
        let said = match unrecorded {
            Some(path) => format!(
                "{said}; its clone's record is gone, so its folder at {} stays as it is, not \
                 closed off, and may hold work that wasn't fetched",
                untrusted::path(&path)
            ),
            None => said,
        };
        let said = match held && ready.is_none() {
            true => format!("{said}; it {WAITS}"),
            false => said,
        };
        self.moved(i, before, Some(clones), &said);
    }

    /// Ticket `i`'s new folder settled: in the main checkout until the pending one is made, with
    /// a fresh conversation for a ticket, as a new folder starts one (then `switched`).
    fn moved(
        &mut self,
        i: usize,
        before: store::Ticket,
        clones: Option<Vec<crate::clone::Record>>,
        said: &str,
    ) {
        let t = &mut self.tickets[i].t;
        t.cwd = t.repo.clone();
        t.created_worktree = false;
        (t.session_id, t.fork, t.prompt_snapshot_off) = (None, None, false);
        self.switched(i, before, clones, said);
    }

    /// Ticket `i`, restarted as it was asked: saved, or put back as it was (`before`, and the
    /// clones' records), and its session asked for.
    fn switched(
        &mut self,
        i: usize,
        before: store::Ticket,
        clones: Option<Vec<crate::clone::Record>>,
        said: &str,
    ) {
        let name = untrusted::line(self.tickets[i].t.display()).to_string();
        if let Err(e) = self.try_save() {
            self.tickets[i].t = before;
            if let Some(clones) = clones {
                self.clones = clones;
            }
            return self.error(format!("{name} wasn't restarted: couldn't save the change: {e}"));
        }
        // A new start, whatever its last session's state was: `start_session` decides, and says
        // why it waits (`Ticket::held`).
        self.tickets[i].end = None;
        self.tickets[i].review_shown.set(false);
        self.tickets[i].status.state = super::AgentState::NotStarted;
        // What its clone's last fetch came to, which a worktree has none of.
        self.tickets[i].fetch_note = None;
        // The user's own ask for its session, at its CLI's usage limit too.
        self.ask_for(i);
        self.toast(format!("{name} {said}"));
    }

    /// The folders clones' records name: a kept one's stays until the user deletes it.
    fn clone_paths(&self) -> Vec<PathBuf> {
        #[cfg(target_os = "linux")]
        return self.clones.iter().map(|r| r.path.clone()).collect();
        #[cfg(not(target_os = "linux"))]
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Listed on Linux, and elsewhere only with a ticket it can restart normally.
    #[test]
    fn the_key_is_listed_where_it_works() {
        assert!(key_works(true, [].into_iter()));
        assert!(!key_works(false, [false].into_iter()));
        assert!(key_works(false, [false, true].into_iter()));
    }

    /// The project's folder when it's free; the next numbered one when a kept clone or anything
    /// on disk has it.
    #[test]
    fn a_taken_folder_gets_the_next_number() {
        let dir = store::scratch::dir();
        let base = dir.join("acme-ENG-52");
        assert_eq!(free_folder(base.clone(), &[]), base);
        assert_eq!(
            free_folder(base.clone(), std::slice::from_ref(&base)),
            dir.join("acme-ENG-52-2")
        );
        std::fs::create_dir_all(dir.join("acme-ENG-52-2")).unwrap();
        assert_eq!(
            free_folder(base.clone(), std::slice::from_ref(&base)),
            dir.join("acme-ENG-52-3")
        );
    }
}
