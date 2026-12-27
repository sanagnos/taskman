//! Adding and closing tickets and agents: the Add form, the close dialog and `taskman add` and
//! `taskman close` all end here. Also stacking (the bases a ticket can start from, where a stacked
//! ticket stands) and renaming an agent.

use super::add_form::START_NEW;
use super::poll::{remove_log_at, remove_status_at};
use super::sync::Msg;
use super::ticket::{Added, clean_label, merged_head, own_worktree};
use super::{AgentState, App, Away, Field, Form, FormKind, Id, Level, Mode, TicketView};
use crate::session::Reaper;
use crate::store::{self, Base, Cli, Ticket};
use crate::{close, events, events_log, github, keys, resume, stack, untrusted, util, worktree};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// What closing a ticket leaves its caller (`close_at`): the claim on its session, for removing
/// its worktree, or why it couldn't be taken; and the reaper of its CLI if one was still running,
/// which the removal waits for before git deletes the folder the CLI ran in, and which is kept
/// otherwise (`keep_reaper`) so a quit waits for it.
pub(super) struct Closed {
    pub(super) hold: Result<resume::Hold, String>,
    pub(super) reaper: Option<Reaper>,
}

/// A ticket closed while git was still creating its worktree, until git is done.
pub(super) struct ClosedCreating {
    pub(super) key: String,
    /// The close asked to keep the worktree (`taskman close --keep-worktree`).
    pub(super) keep: bool,
    /// git's thread, which a quit waits for.
    pub(super) thread: Option<std::thread::JoinHandle<()>>,
    /// The thread had ended at the last check (`may_quit`).
    pub(super) ended: bool,
}

/// The toast for ticket `key`'s worktree, which git finished creating after the ticket closed.
fn closed_while_created(key: &str, w: &close::Worktree) -> String {
    let what = format!("{key} closed while its worktree was being created");
    match w {
        close::Worktree::Removed(done) => format!("{what}. {done}"),
        close::Worktree::Kept(path, why) => {
            format!("{what}. Kept {}: {why}", untrusted::path(path))
        }
        close::Worktree::Asked(path)
        | close::Worktree::NotOurs(path)
        | close::Worktree::Clone(path, _)
        | close::Worktree::Unrecorded(path) => {
            format!("{what}. Kept {}", untrusted::path(path))
        }
        close::Worktree::None => what,
    }
}

/// Why an agent isn't added, or a session renamed, by a name with nothing its key could use.
pub(super) const NAMELESS: &str = "Use letters or digits in the name";

/// Why an agent isn't added or started sandboxed yet: agents work in the main checkout.
pub(super) const AGENT_NOT_SANDBOXED: &str = "agents don't run sandboxed yet";

/// Whether ticket `t` would work on or start from `w`'s branch: it's that clone's own ticket, added
/// again say, or its branch or its base's is that one, made already or still to make.
fn on_worked(t: &Ticket, w: &store::Worked) -> bool {
    let pending = t.pending_worktree.as_ref();
    let branches = [
        t.branch.as_ref(),
        t.base.as_ref().map(|b| &b.branch),
        pending.and_then(|p| p.branch.as_ref()),
        pending.and_then(|p| p.base.as_ref()).map(|b| &b.branch),
    ];
    w.repo == t.repo && (w.key == t.key || branches.into_iter().flatten().any(|b| *b == w.branch))
}

impl App {
    /// Where ticket `t` stands in its stack, when it's stacked. Whether the base merged is known
    /// while the base ticket is open; otherwise the PR's target tells.
    pub fn stack_of<'a>(&'a self, t: &'a Ticket) -> Option<(&'a Base, stack::State)> {
        let base = t.base.as_ref()?;
        let pr = |key: &str| {
            self.tickets.iter().find(|tv| tv.t.is(&t.repo, key)).and_then(|tv| tv.pr.data.as_ref())
        };
        let base_merged =
            pr(&base.key).map(|p| p.as_ref().is_some_and(|p| p.state == github::PrState::Merged));
        Some((base, stack::state(base, pr(&t.key).and_then(Option::as_ref), base_merged)))
    }

    /// Where the ticket's PR goes, for the sidebar: the PR's target when it isn't the default
    /// branch, by key when it's another ticket's branch, and true when that base has merged (the
    /// PR would land in a dead branch). Before a PR exists, a stacked ticket's base.
    pub fn pr_target(&self, tv: &TicketView) -> Option<(String, bool)> {
        let stack = self.stack_of(&tv.t);
        match tv.pr.data.as_ref().and_then(Option::as_ref) {
            Some(pr)
                if pr.state == github::PrState::Open
                    && pr.base != self.default_branch(&tv.t.repo) =>
            {
                let label = self
                    .tickets
                    .iter()
                    .find(|x| {
                        x.t.repo == tv.t.repo
                            && x.t.key != tv.t.key
                            && x.t.branch.as_deref() == Some(pr.base.as_str())
                    })
                    .map(|x| x.t.key.clone())
                    .or_else(|| {
                        tv.t.base.as_ref().filter(|b| b.branch == pr.base).map(|b| b.key.clone())
                    })
                    .unwrap_or_else(|| util::truncate(&untrusted::line(&pr.base), 14));
                Some((label, matches!(stack, Some((_, stack::State::Stale)))))
            }
            None => {
                stack.filter(|(_, s)| *s == stack::State::Open).map(|(b, _)| (b.key.clone(), false))
            }
            _ => None,
        }
    }

    /// The project's tickets another ticket can stack on: open, with a branch of their own.
    pub(super) fn base_candidates(&self, p: usize, except: Option<&str>) -> Vec<Base> {
        let repo = &self.projects[p].repo;
        self.tickets
            .iter()
            .filter(|tv| {
                tv.t.repo == *repo
                    && tv.t.agent.is_none()
                    && !self.sandboxed(&tv.t)
                    && !tv.waiting()
                    && Some(tv.t.key.as_str()) != except
            })
            .filter_map(|tv| {
                Some(Base {
                    key: tv.t.key.clone(),
                    branch: tv.t.branch.clone()?,
                    extra: Default::default(),
                })
            })
            .collect()
    }

    /// The base named `key` in project `p`, or why a ticket can't stack on it.
    pub(super) fn base_named(&self, p: usize, key: &str) -> Result<Base, String> {
        if let Some(b) = self.base_candidates(p, None).into_iter().find(|b| b.key == key) {
            return Ok(b);
        }
        let proj = &self.projects[p];
        Err(match self.tickets.iter().find(|tv| tv.t.is(&proj.repo, key) && tv.t.agent.is_none()) {
            // Its branch is in its own clone, which nothing else works in.
            Some(tv) if self.sandboxed(&tv.t) => {
                format!("{key} is sandboxed, so nothing stacks on it; start from the main branch")
            }
            None => format!("{key} isn't open in {}; add it first", untrusted::line(&proj.name)),
            Some(tv) if tv.creating => {
                format!("{key}'s worktree is still being created; try again in a moment")
            }
            Some(tv) if tv.waiting() => {
                format!("{key} has no worktree yet; retry it or choose the main checkout")
            }
            Some(_) => format!("{key} has no branch yet to stack on"),
        })
    }

    /// The project's default branch name, like `main`.
    pub fn default_branch(&self, repo: &Path) -> String {
        self.default_branch_of(repo).name
    }

    /// As `worktree::default_branch_of`, asked once a project.
    pub fn default_branch_of(&self, repo: &Path) -> worktree::DefaultBranch {
        self.default_branches
            .borrow_mut()
            .entry(repo.to_path_buf())
            .or_insert_with(|| worktree::default_branch_of(repo))
            .clone()
    }

    /// `add_ticket_as`, sandboxed as its project's default says (`taskman add`).
    pub(super) fn add_ticket(
        &mut self,
        p: usize,
        key: String,
        cli: Cli,
        create: bool,
        base: Option<Base>,
        focus: bool,
    ) -> Result<Added, String> {
        let sandboxed = self.projects[p].sandboxed;
        self.add_ticket_as(p, key, cli, create, base, focus, sandboxed)
    }

    /// Adds ticket `key` to project `p`, creating its worktree when `create` and it has none,
    /// from `base`'s branch when given, or its clone when `sandboxed`. `focus` selects it, as the
    /// Add form does; without it (`taskman add`) the selection stays and the sidebar marks the
    /// ticket new. Err while its worktree from an earlier close is still being removed.
    #[expect(clippy::too_many_arguments, reason = "each is one of the Add form's fields")]
    pub(super) fn add_ticket_as(
        &mut self,
        p: usize,
        key: String,
        cli: Cli,
        create: bool,
        base: Option<Base>,
        focus: bool,
        sandboxed: bool,
    ) -> Result<Added, String> {
        let repo = self.projects[p].repo.clone();
        if let Some(i) = self.tickets.iter().position(|tv| tv.t.is(&repo, &key)) {
            if focus {
                self.select(i);
            }
            return Ok(Added::Open(i));
        }
        if resume::peek(&resume::owner_file(&repo, &key)) == resume::Owner::Closing {
            return Err(resume::closing(&key));
        }
        // A sandboxed ticket works in a clone of its own, made for it: never the main checkout,
        // nor a worktree git finds for its key, where its work would run unsandboxed.
        if sandboxed && !create {
            return Err(format!(
                "{} would be sandboxed, and a sandboxed ticket works in a clone of its own, never \
                 in the main checkout: add it with a clone",
                untrusted::line(&key)
            ));
        }
        if let Some(why) = self.sandbox_refused(p, cli, sandboxed) {
            return Err(match focus {
                true => format!("{why}. To add it normally, turn Sandbox off"),
                // `taskman add` goes by the project's default and has no option for it.
                false => {
                    format!("{why}. To add it normally, the user turns Sandbox off in the Add form")
                }
            });
        }
        let found = match sandboxed {
            true => None,
            false => github::find_worktree(&repo, &key, &self.taken(&repo, &key)),
        };
        if let Some((path, _)) = &found
            && let Some(r) = crate::clone::owner_of(path, &self.guards())?
        {
            return Err(format!(
                "{}, which git lists as {}'s worktree: if that's stale, run git worktree prune, \
                 then add it again",
                crate::clone::a_clones(path, r),
                untrusted::line(&key)
            ));
        }
        // What a hook of its last session wrote after the ticket closed (see `TicketView::takes`).
        remove_status_at(&store::status_file(&repo, &key));
        events::forget_place(&repo, &key);
        remove_log_at(&store::status_file(&repo, &key));
        let create =
            sandboxed || (found.is_none() && create && self.gh(&repo) != github::Gh::NotGit);
        let (cwd, branch) = match found {
            Some((path, b)) => (path, Some(b)),
            None => (repo.clone(), None),
        };
        let mut tv = TicketView::new(Ticket {
            key,
            repo,
            cwd,
            cli,
            branch,
            session_id: None,
            seen_jira: None,
            seen_gh: None,
            agent: None,
            role: None,
            label: None,
            created_worktree: false,
            base: None,
            pending_worktree: None,
            fork: None,
            clone_id: None,
            prompt_snapshot_off: false,
            sandboxed,
            made_branch: None,
            review: false,
            extra: Default::default(),
        });
        if create {
            tv.t.pending_worktree = Some(store::PendingWorktree { base, ..Default::default() });
        }
        // Added normal after closing sandboxed, or on a branch a sandboxed session worked on: it
        // has what that session committed.
        let held = !sandboxed && self.clone_worked(&tv.t);
        match &mut tv.t.pending_worktree {
            Some(pending) => pending.review = held,
            None => tv.t.review = held,
        }
        // Closed a moment ago, its CLI may still be stopping: the new session waits for it.
        tv.reaper = self.take_reaper(&tv.t.repo, &tv.t.key);
        self.tickets.push(tv);
        if create {
            self.create_worktree(p, self.tickets.len() - 1);
        }
        self.prefs.codex_explained |= !cli.is_default();
        Ok(Added::New(self.show_added(p, focus)))
    }

    /// Shows the ticket or agent just added (the last one) in project `p`, and saves.
    fn show_added(&mut self, p: usize, focus: bool) -> usize {
        let i = self.tickets.len() - 1;
        self.projects[p].collapsed = false;
        if focus {
            let was_shown = self.shown(self.sel);
            if let Some(prev) = self.tickets.get_mut(self.sel) {
                if was_shown {
                    prev.leave();
                } else {
                    prev.clear_fresh();
                }
            }
            self.sel = i;
        } else {
            self.tickets[i].new = true;
        }
        self.save();
        if focus {
            self.zoom_to_selected();
        }
        i
    }

    /// Runs the selected ticket's session in the main checkout after its worktree failed, as the
    /// user chose.
    pub(super) fn use_main_checkout(&mut self) {
        if self.tickets.get(self.sel).is_some_and(|tv| self.sandboxed(&tv.t)) {
            self.warn(format!(
                "{} M isn't for a sandboxed ticket: its session runs in its own clone only",
                keys::prefix()
            ));
            return;
        }
        // A session may have worked there since its worktree failed.
        let worked = self.tickets.get(self.sel).is_some_and(|tv| self.clone_worked(&tv.t));
        let Some(tv) = self.tickets.get_mut(self.sel) else { return };
        if tv.creating || tv.t.pending_worktree.as_ref().is_none_or(|w| w.error.is_none()) {
            self.warn(format!(
                "{} M is for a ticket whose worktree couldn't be created",
                keys::prefix()
            ));
            return;
        }
        // Its hold for a clone's commits stays: the main checkout may be on that branch too.
        let p = tv.t.pending_worktree.take();
        let left = p.as_ref().and_then(|p| p.left.clone());
        tv.t.review |= worked || p.is_some_and(|p| p.review);
        // One being made again in place of a worktree that's gone was in its own folder.
        tv.t.cwd = tv.t.repo.clone();
        tv.t.created_worktree = false;
        let mut msg =
            format!("{} runs in the main checkout {}", tv.t.key, store::tilde(&tv.t.repo));
        if tv.t.review {
            msg.push_str(&format!("; it {}", super::switch::WAITS));
        }
        // The user's own ask for its session, which starts there now.
        self.ask_for(self.sel);
        self.save();
        match left {
            Some(left) => self.warn(format!("{msg}; {left}")),
            None => self.toast(msg),
        }
    }

    /// `add_agent_as`, normal whatever its project's default (`taskman add`, a fork): agents run
    /// in the main checkout until they can have clones of their own, so one that coordinates
    /// sandboxed tickets keeps working beside them.
    pub(super) fn add_agent(
        &mut self,
        p: usize,
        name: &str,
        cli: Cli,
        role: Option<String>,
        focus: bool,
    ) -> Result<Added, String> {
        self.add_agent_as(p, name, cli, role, focus, false, None)
    }

    /// Adds a project agent: a session in the repo's main checkout, with no ticket. `focus` as
    /// for `add_ticket`. A `role` replaces the agent's; its session picks it up at its next start.
    ///
    /// It starts a new conversation, also under a closed agent's name: that one's chat stays in
    /// `closed_agents`. Only `resume`, the session id of one of the name's `old_chats`, picks a
    /// chat back up, in the CLI it's in whatever `cli` says, with its role unless one is given.
    #[expect(clippy::too_many_arguments, reason = "each is a choice of the Add form")]
    pub(super) fn add_agent_as(
        &mut self,
        p: usize,
        name: &str,
        cli: Cli,
        role: Option<String>,
        focus: bool,
        sandboxed: bool,
        resume: Option<&str>,
    ) -> Result<Added, String> {
        let name = store::slug(name);
        if name.is_empty() {
            return Err(NAMELESS.into());
        }
        let role = role.map(|r| untrusted::clean(&r));
        let repo = &self.projects[p].repo;
        if let Some(i) = self.tickets.iter().position(|tv| tv.t.is_agent(repo, &name)) {
            if role.is_some() {
                self.tickets[i].t.role = role;
                self.save();
            }
            if focus {
                self.select(i);
            }
            return Ok(Added::Open(i));
        }
        // Agents work in the main checkout, where a sandboxed session never runs.
        if sandboxed {
            return Err(format!("{AGENT_NOT_SANDBOXED}: add it with Sandbox off"));
        }
        let key = store::agent_key(&self.projects[p].name, &name);
        // An agent added before the project was renamed can have it: agent web-x of project
        // acme is acme-web-x, and so is agent x once the project is acme-web.
        if self.tickets.iter().any(|tv| tv.t.is(repo, &key)) {
            return Err(format!(
                "✦ {key} is already a session name in this project: pick another name"
            ));
        }
        let resumed = match resume {
            None => None,
            Some(sid) => {
                let chat = self.old_chats(p, &name).into_iter().find(|c| c.session_id == sid);
                let there = |c: &store::ClosedAgent| c.cli.has_conversation(sid);
                let Some(chat) = chat.filter(there) else {
                    return Err(format!("✦ {name}'s old chat is gone: set Chat to {START_NEW}"));
                };
                self.projects[p].closed_agents.retain(|c| !c.is_chat(chat.cli, sid));
                self.toast(format!("Resuming ✦ {name}'s {} chat", chat.cli.label()));
                Some(chat)
            }
        };
        let cli = resumed.as_ref().map_or(cli, |c| c.cli);
        let role = role.or_else(|| resumed.as_ref().and_then(|c| c.role.clone()));
        // A fork's conversation still carries its source's recorded system prompt.
        let prompt_snapshot_off = resumed.as_ref().is_some_and(|c| c.prompt_snapshot_off);
        let session_id = resumed.map(|c| c.session_id);
        let repo = self.projects[p].repo.clone();
        let t = Ticket {
            key,
            repo: repo.clone(),
            cwd: repo,
            cli,
            branch: None,
            session_id,
            seen_jira: None,
            seen_gh: None,
            agent: Some(name),
            role,
            label: None,
            created_worktree: false,
            base: None,
            pending_worktree: None,
            fork: None,
            clone_id: None,
            prompt_snapshot_off,
            sandboxed,
            made_branch: None,
            review: false,
            extra: Default::default(),
        };
        self.prefs.codex_explained |= !cli.is_default();
        // What an agent closed under this name left, or a hook of its last session wrote after it
        // closed (see `TicketView::takes`): none of it is this one's.
        self.remove_files(&t);
        let mut tv = TicketView::new(t);
        // Closed a moment ago, its CLI may still be stopping, and this one may resume its
        // conversation: the new session waits for it.
        tv.reaper = self.take_reaper(&tv.t.repo, &tv.t.key);
        self.tickets.push(tv);
        Ok(Added::New(self.show_added(p, focus)))
    }

    /// The chats of project `p`'s closed agents called `name`, the last closed first, but for those
    /// a session has now (one can have moved onto a closed agent's with its CLI's own `/resume`).
    /// None while an agent by that name is open, as adding it only switches to it. Whether each can
    /// be resumed is up to its transcript still being there.
    pub(super) fn old_chats(&self, p: usize, name: &str) -> Vec<store::ClosedAgent> {
        let (name, project) = (store::slug(name), &self.projects[p]);
        if self.tickets.iter().any(|tv| tv.t.is_agent(&project.repo, &name)) {
            return Vec::new();
        }
        let open =
            |sid: &str| self.tickets.iter().any(|tv| tv.t.session_id.as_deref() == Some(sid));
        let named = project.closed_agents.iter().rev().filter(|c| c.name == name);
        named.filter(|c| !c.session_id.is_empty() && !open(&c.session_id)).cloned().collect()
    }

    /// Whether a normal ticket `t` would run what a sandboxed session committed, which the user
    /// hasn't said yes to (`worked_branches`): it's held until they do (`Ticket::held`).
    pub(in crate::app) fn clone_worked(&self, t: &Ticket) -> bool {
        !self.worked_branches(t).is_empty()
    }

    /// The branches with sandboxed sessions' commits that ticket `t` would work on or start from:
    /// its own clones', and those its branch or its base's is (`App::worked`), with its base's when
    /// that ticket is held itself.
    pub fn worked_branches(&self, t: &Ticket) -> Vec<String> {
        let held_base =
            [t.base.as_ref(), t.pending_worktree.as_ref().and_then(|w| w.base.as_ref())]
                .into_iter()
                .flatten()
                .filter(|b| self.tickets.iter().any(|tv| tv.t.is(&t.repo, &b.key) && tv.t.held()))
                .map(|b| b.branch.clone());
        let mut names: Vec<String> =
            self.worked.iter().filter(|w| on_worked(t, w)).map(|w| w.branch.clone()).collect();
        names.extend(held_base);
        names.sort();
        names.dedup();
        names
    }

    /// Whether ticket or agent `t`'s session can be messaged, from a project's agent or another
    /// session: one in a CLI that takes messages, and not sandboxed, as nothing reaches into its
    /// cage.
    pub fn messageable(&self, t: &Ticket) -> bool {
        t.cli.messages_agents() && !self.sandboxed(t)
    }

    /// Whether `tv` waits for the user to look at what a sandboxed session committed, all of it on
    /// its branch by now: its pane says so, and Enter is the yes (`looked`).
    pub fn waits_for_look(&self, tv: &TicketView) -> bool {
        // Its clone's last fetch brings commits still: its worktree waits for that first.
        #[cfg(target_os = "linux")]
        if tv.t.pending_worktree.is_some() && self.clone_closing(&tv.t) {
            return false;
        }
        let here = tv.session.is_none() && tv.away.is_none() && !tv.switching;
        here && tv.t.held() && !self.sandboxed(&tv.t)
    }

    /// The user's yes to ticket `i`'s hold, its pane having said what it's for: its worktree is
    /// made, or its session starts. The branches it named hold no ticket from now on, but for one a
    /// clone still works on, which can get more commits; a ticket held already still asks.
    pub(super) fn looked(&mut self, i: usize) {
        let Some(tv) = self.tickets.get_mut(i) else { return };
        tv.review_shown.set(false);
        tv.t.review = false;
        if let Some(pending) = &mut tv.t.pending_worktree {
            (pending.review, pending.looked) = (false, true);
        }
        let (t, clones) = (&self.tickets[i].t, &self.clones);
        self.worked.retain(|w| {
            let at_work = clones.iter().any(|r| {
                r.stage != crate::clone::Stage::Kept
                    && r.owner.repo == w.repo
                    && r.branch == w.branch
            });
            at_work || !on_worked(t, w)
        });
        self.save();
    }

    /// Why a session with `cli` can't run sandboxed in project `p`, if it can't: Codex, a folder
    /// that isn't a git repository, clones kept inside the checkout, or a system other than Linux.
    /// Said of a ticket being added and of one already there, so how to add it is the caller's.
    pub(super) fn sandbox_refused(&self, p: usize, cli: Cli, sandboxed: bool) -> Option<String> {
        if !sandboxed {
            return None;
        }
        if !cfg!(target_os = "linux") {
            return Some("sandboxed sessions are Linux only for now".into());
        }
        if cli != Cli::Claude {
            return Some(format!("{} sessions don't run sandboxed", cli.label()));
        }
        if self.gh(&self.projects[p].repo) == github::Gh::NotGit {
            return Some(
                "the project's folder isn't a git repository, so there's no clone to sandbox it in"
                    .into(),
            );
        }
        if self.projects[p].worktrees.inside {
            return Some(
                "a sandboxed session's clone can't go inside the main checkout: set Folder to \
                 beside it in Project settings"
                    .into(),
            );
        }
        #[cfg(target_os = "linux")]
        return self.sandbox_refusal(p).err();
        #[cfg(not(target_os = "linux"))]
        None
    }

    /// The worktree git finished for ticket `key` after the ticket closed. No session ran in it, so
    /// it goes as the close dialog's `r` removes one, when the removal check finds nothing to lose.
    /// It stays when the close asked to keep it (`keep`), when git didn't make it now (the folder
    /// already was the branch's worktree: someone else's), or when the ticket's project was
    /// deleted, which keeps worktrees. Returns the toast, when it says so at once.
    pub(super) fn created_after_close(
        &mut self,
        repo: PathBuf,
        key: String,
        c: worktree::Created,
        keep: bool,
    ) -> Option<String> {
        let kept = |path: PathBuf| Some(closed_while_created(&key, &close::Worktree::Asked(path)));
        if keep || !c.made || !self.projects.iter().any(|p| p.repo == repo) {
            return kept(c.path);
        }
        // Held while git removes it, so the ticket can't be added back into the folder meanwhile;
        // without it, nothing would keep a new session out, so the folder stays.
        let hold = match resume::take(&resume::owner_file(&repo, &key)) {
            Ok(Ok(hold)) => hold.closing(),
            // Open again somewhere: whoever runs it has the folder now.
            Ok(Err(_)) => return kept(c.path),
            Err(e) => {
                let w = close::Worktree::Kept(c.path, close::unreserved(&e));
                return Some(closed_while_created(&key, &w));
            }
        };
        let (tx, name, path, branch) = (self.tx.clone(), key.clone(), c.path, c.branch);
        let removal = std::thread::spawn(store::job(move || {
            let w = close::remove_worktree(&repo, &path, None, Some(&branch), &hold);
            drop(hold);
            let _ = tx.send(Msg::Toast(Level::Warn, closed_while_created(&key, &w)));
        }));
        self.removing.push((vec![name], removal));
        None
    }

    /// Asks before closing the selected ticket. The dialog opens at once; whether the worktree
    /// taskman created for it could go too is checked on a thread (`close_checked`), as git can
    /// take seconds on a big worktree, and removing it is offered only once that answers.
    pub(super) fn confirm_close(&mut self) {
        if let Some(e) = self.close_refusal(self.sel) {
            return self.warn(e);
        }
        (self.close_check, self.close_unchecked, self.close_checking) = (None, None, None);
        // An agent's CLI reports its id as it starts, before it has written a transcript to resume.
        self.close_chat = self.tickets.get(self.sel).and_then(|tv| {
            let sid = tv.t.session_id.as_deref().filter(|_| tv.t.agent.is_some())?;
            tv.t.cli.has_conversation(sid).then_some(tv.t.cli)
        });
        self.mode = Mode::ConfirmClose;
        // Not a worktree of taskman's, or a sandboxed ticket, whose clone the close keeps (or,
        // never ready, takes away): the dialog offers nothing.
        let own = |tv: &&TicketView| own_worktree(tv) && tv.t.clone_id.is_none();
        let Some(tv) = self.tickets.get(self.sel).filter(own) else {
            return;
        };
        let what = format!("checking {}'s worktree", tv.t.display());
        let ticket: Id = (tv.t.repo.clone(), tv.t.key.clone());
        let (cwd, branch, merged) = (tv.t.cwd.clone(), tv.t.branch.clone(), merged_head(tv));
        self.checks += 1;
        let id = self.checks;
        self.close_checking = Some((id, ticket.clone()));
        let failed = ticket.clone();
        self.reporter().spawn(
            what,
            move || {
                let check = worktree::removal_check(&ticket.0, &cwd, merged.as_deref());
                let check = check.map(|c| c.map(|c| c.for_ticket(branch.as_deref())));
                Msg::CloseChecked(id, ticket, check)
            },
            move |e| Msg::CloseChecked(id, failed, Err(e)),
        );
    }

    /// The close dialog's worktree check answered: taken only by the dialog that asked, while it's
    /// still open on the ticket checked, else dropped. Err (git failed, or the check panicked)
    /// offers nothing and says why, as `taskman close` does.
    pub(super) fn close_checked(
        &mut self,
        id: u64,
        ticket: &Id,
        check: Result<Option<worktree::RemoveCheck>, String>,
    ) {
        let asked = self.close_checking.as_ref().is_some_and(|(n, t)| *n == id && t == ticket);
        if !matches!(self.mode, Mode::ConfirmClose) || !asked {
            return;
        }
        self.close_checking = None;
        // The dialog names the selected ticket: another one now gets nothing offered.
        if !self.tickets.get(self.sel).is_some_and(|tv| tv.t.is(&ticket.0, &ticket.1)) {
            return;
        }
        (self.close_check, self.close_unchecked) = match check {
            Ok(check) => (check, None),
            Err(e) => (None, Some(e)),
        };
    }

    /// Why ticket `i` can't close: its session runs in another terminal (`taskman resume`), which
    /// would go on running there, in a worktree the close could remove.
    fn close_refusal(&self, i: usize) -> Option<String> {
        let tv = self.tickets.get(i)?;
        let owner = resume::peek(&resume::owner_file(&tv.t.repo, &tv.t.key));
        owner.elsewhere().then(|| close::elsewhere(tv.t.display()))
    }

    /// Closes ticket `i`: its session stops (its CLI is hung up and reaped, `Closed::reaper`)
    /// and it leaves the list; a closed agent's chat is kept, to resume from the Add form.
    /// Removing its worktree is the caller's, after this and after the reaper, holding the
    /// session's owner lock this returns until it's done: while it's held (`Owner::Closing`) the
    /// ticket can't be added again nor its session started, here or with `taskman resume`, so the
    /// removal never deletes a folder a new session runs in. `Closed::hold` is Err when the
    /// ticket closed but the lock couldn't be taken (the state folder can't be written, say),
    /// with why: the worktree must stay then, as nothing reserves the folder. Err, with nothing
    /// changed, while its session runs elsewhere (the dialog checks as it opens, but the session
    /// may have moved since), or when the state can't be saved: the ticket stays open, its session
    /// running and claimed, as `taskman resume` would still find it. The Err is `taskman close`'s
    /// outcome: `Elsewhere` or `Unsaved`.
    pub(super) fn close_at(&mut self, i: usize) -> Result<Closed, close::Outcome> {
        if i >= self.tickets.len() {
            return Ok(Closed { hold: Err("there's no such ticket".into()), reaper: None });
        }
        if self.close_refusal(i).is_some() {
            return Err(close::Outcome::Elsewhere);
        }
        if self.tickets[i].switching {
            let why = "its worktree is being removed for its clone; close it once that's done";
            return Err(close::Outcome::Unsaved(why.into()));
        }
        #[cfg(target_os = "linux")]
        if let Some(why) = self.clone_busy(i) {
            return Err(close::Outcome::Unsaved(why));
        }
        let tv = &mut self.tickets[i];
        // Taken before anything changes; kept from the pane's session, else claimed now. A state
        // folder that can't be written doesn't stop tickets closing, only removing.
        let taken = tv.take_hold();
        let from_pane = taken.is_some();
        let hold = match taken {
            Some(hold) => Ok(hold),
            None => match resume::take(&resume::owner_file(&tv.t.repo, &tv.t.key)) {
                Ok(Ok(hold)) => Ok(hold),
                Ok(Err(_)) => return Err(close::Outcome::Elsewhere),
                Err(e) => Err(close::unreserved(&e)),
            },
        };
        // Saved before anything that's hard to undo: until the state no longer lists it, `taskman
        // resume` finds it, so its session stays claimed while its CLI runs, and its worktree
        // stays.
        let shown = self.shown(i);
        let tv = self.tickets.remove(i);
        let clones = self.clones.clone();
        #[cfg(target_os = "linux")]
        self.close_clone(&tv.t);
        let (sel, p) = (self.sel, self.projects.iter().position(|p| p.repo == tv.t.repo));
        let closed = p.map(|p| {
            let project = &self.projects[p];
            (p, project.closed_agents.clone(), project.closed_tickets.clone())
        });
        if let Some(p) = p
            && tv.t.agent.is_none()
        {
            self.projects[p].note_closed(&tv.t.key);
        }
        // Beside the chats of others closed under its name, never in place of one. Kept also when
        // its transcript isn't found, which may be only for now; without an id there's no chat.
        if let Some(name) = &tv.t.agent
            && let Some(session_id) = tv.t.session_id.clone()
            && let Some(p) = p
        {
            let closed = &mut self.projects[p].closed_agents;
            closed.retain(|c| !c.is_chat(tv.t.cli, &session_id));
            closed.push(store::ClosedAgent {
                name: name.clone(),
                session_id,
                cli: tv.t.cli,
                role: tv.t.role.clone(),
                prompt_snapshot_off: tv.t.prompt_snapshot_off,
                extra: Default::default(),
            });
        }
        if i < self.sel {
            self.sel -= 1;
        }
        self.sel = self.sel.min(self.tickets.len().saturating_sub(1));
        if let Err(e) = self.try_save() {
            if let Some((p, agents, tickets)) = closed {
                self.projects[p].closed_agents = agents;
                self.projects[p].closed_tickets = tickets;
            }
            self.clones = clones;
            self.tickets.insert(i, tv);
            self.sel = sel;
            if from_pane {
                self.tickets[i].hold = hold.ok();
            }
            return Err(close::Outcome::Unsaved(e));
        }
        let mut tv = tv;
        let hold = hold.map(resume::Hold::closing);
        tv.stop_session();
        let reaper = tv.take_reaper();
        self.remove_files(&tv.t);
        if tv.creating {
            let (key, thread) = (tv.t.key.clone(), tv.creation.take());
            let closed = ClosedCreating { key, keep: false, thread, ended: false };
            self.closed_creating.insert(tv.creation_id, closed);
        }
        self.selection = None;
        if shown {
            self.closed_shown(p);
        }
        if self.mark_selected() {
            self.save();
        }
        Ok(Closed { hold, reaper })
    }

    pub(super) fn open_rename_form(&mut self) {
        let Some(tv) = self.tickets.get(self.sel) else { return };
        let Some(name) = tv.t.agent.clone() else {
            let mut form = Form::new(
                FormKind::TicketTitle(tv.t.repo.clone(), tv.t.key.clone()),
                "Ticket title",
                vec![Field::text(
                    "Title",
                    tv.t.label.clone().unwrap_or_default(),
                    "shown under its key, kept in taskman",
                )],
            );
            // The hint on the card leads here, so this says why the tracker gave none. On its own
            // above the field: a form too tall for the window loses its top rows first, and one
            // field has no keys to scroll them back.
            form.note = tv.no_tracker_title(&self.access(&tv.t));
            self.mode = Mode::Form(Box::new(form));
            return;
        };
        let mut form = Form::new(
            FormKind::RenameAgent(self.sel),
            "Rename agent",
            vec![Field::text(
                "Name",
                name,
                "letters, digits and dashes; short names fit the sidebar",
            )],
        );
        form.note = Some(format!(
            "Its {} session restarts on the same conversation under the new name.",
            tv.t.cli.label()
        ));
        self.mode = Mode::Form(Box::new(form));
    }

    /// Sets the title of ticket `key` in the project in `repo`, or clears it with `text` empty, as
    /// `prefix e` and `taskman title` do. The session isn't touched: unlike an agent's name, this
    /// is only what the card shows. Returns the title as saved; Err, with nothing changed, for what
    /// isn't an open ticket, or text with nothing left to show once cleaned or cut.
    pub(super) fn set_label(
        &mut self,
        repo: &Path,
        key: &str,
        text: &str,
    ) -> Result<Option<String>, String> {
        let shown = untrusted::line(key);
        let Some(tv) = self.tickets.iter_mut().find(|tv| tv.t.is(repo, key)) else {
            return Err(format!("{shown} isn't open in taskman"));
        };
        if tv.t.agent.is_some() {
            return Err(format!("{shown} is an agent, which goes by its name"));
        }
        let label = clean_label(text);
        if label.is_none() && !text.is_empty() {
            // Visible, but not in what fits: hundreds of combining marks ahead of the text.
            if !util::blank(&untrusted::line(text)) {
                return Err(format!(
                    "{shown}'s title would show nothing once cut to fit: put the words first"
                ));
            }
            return Err(format!(
                "{shown}'s title would be empty once cleaned: give it words to show, or leave it \
                 empty to clear it"
            ));
        }
        tv.t.label.clone_from(&label);
        self.save();
        self.dirty.store(true, Ordering::Relaxed);
        Ok(label)
    }

    /// Renames an agent. Claude only takes --name at startup (and the status file follows the
    /// name), so the session restarts and resumes its conversation under the new name; other
    /// sessions now reach it by that name. The new name is claimed before anything changes, and
    /// the claim kept for the restart: with the new key saved and nothing holding its owner lock,
    /// `taskman resume` could start a second copy of the conversation while the old CLI is still
    /// stopping. The rename is saved before the session stops and the old name's claim goes.
    /// Err, with nothing changed, when either name's claim can't be taken or the rename can't be
    /// saved.
    pub(super) fn rename_agent(&mut self, i: usize, input: &str) -> Result<(), String> {
        let name = store::slug(input);
        if name.is_empty() {
            return Err(NAMELESS.into());
        }
        let Some(p) = self.project_of(&self.tickets[i].t) else {
            return Err("This agent's project is gone".into());
        };
        if self.tickets[i].t.agent.as_deref() == Some(name.as_str()) {
            self.mode = Mode::Normal;
            return Ok(());
        }
        let repo = &self.projects[p].repo;
        if self.tickets.iter().any(|tv| tv.t.is_agent(repo, &name)) {
            return Err(format!("This project already has an agent called {name}"));
        }
        let key = store::agent_key(&self.projects[p].name, &name);
        if self.tickets.iter().any(|tv| tv.t.is(repo, &key)) {
            return Err(format!(
                "✦ {key} is already a session name in this project: pick another name"
            ));
        }
        if matches!(self.tickets[i].away, Some(Away::Outside | Away::Leaving(_))) {
            return Err(elsewhere());
        }
        let tv = &mut self.tickets[i];
        let old_path = resume::owner_file(&tv.t.repo, &tv.t.key);
        // The old name's claim: the pane's, or taken now, as another terminal may have started
        // the session since the last poll. Held until the rename is saved (see below).
        let from_pane = tv.hold.is_some();
        let old_hold = match tv.hold.take() {
            Some(hold) => hold,
            None => match resume::take(&old_path) {
                Ok(Ok(hold)) => hold,
                Ok(Err(_)) => return Err(elsewhere()),
                Err(e) => return Err(lock_failed(tv.t.display(), &e)),
            },
        };
        let new_hold = match resume::take(&resume::owner_file(&tv.t.repo, &key)) {
            Ok(Ok(hold)) => Ok(hold),
            Ok(Err(_)) => Err(close::elsewhere(&name)),
            Err(e) => Err(lock_failed(&name, &e)),
        };
        let new_hold = match new_hold {
            Ok(hold) => hold,
            Err(why) => {
                if from_pane {
                    tv.hold = Some(old_hold);
                }
                return Err(why);
            }
        };
        // Saved before anything that's hard to undo: until the new name is, `taskman resume`
        // finds the agent under the old one, which must stay claimed while its CLI runs.
        let tv = &mut self.tickets[i];
        let old_t = tv.t.clone();
        let old = tv.t.agent.replace(name.clone()).unwrap_or_default();
        tv.t.key = key;
        if let Err(e) = self.try_save() {
            let tv = &mut self.tickets[i];
            tv.t = old_t;
            if from_pane {
                tv.hold = Some(old_hold);
            }
            return Err(format!("✦ {old} keeps its name: {e}"));
        }
        let tv = &mut self.tickets[i];
        // The new name's session starts once this one's CLI is gone (`start_session`), under
        // the claim taken above, which it keeps as a restart does.
        tv.stop_session();
        tv.hold = Some(new_hold.taskman());
        tv.away = None;
        tv.status.state = AgentState::NotStarted;
        self.mode = Mode::Normal;
        // The old name's claim goes now, not once the old CLI is reaped: it kept `taskman
        // resume` off the old name, and with the rename saved nothing can resume the old name
        // any more (the command finds sessions in the saved state, and checks again once it
        // holds the claim). The CLI still stopping is the renamed agent's, kept out of the pane
        // by its reaper and off `taskman resume` by the new name's claim.
        drop(old_hold);
        // Its log goes with it, under the new name.
        let log = |t: &Ticket| events_log::log_path(&store::status_file(&t.repo, &t.key));
        let _ = std::fs::rename(log(&old_t), log(&self.tickets[i].t));
        let new_key = self.tickets[i].t.key.clone();
        let old_id = (old_t.repo.clone(), old_t.key.clone());
        self.rename_messages(&old_id, &new_key);
        let new_t = self.tickets[i].t.clone();
        self.rename_asker(&old_t, &new_t);
        self.rename_posts(&old_id, &new_t);
        // It's the same conversation, which has read what it has.
        events::rename_place(&old_t.repo, &old_t.key, &new_key);
        self.remove_files(&old_t);
        self.toast(format!("Renamed ✦ {old} to ✦ {name}"));
        Ok(())
    }
}

/// The toast for ticket `name`, which `close_at` left open as `o` says.
pub(super) fn left_open(name: &str, o: &close::Outcome) -> String {
    match o {
        close::Outcome::Unsaved(e) => close::unsaved(name, e),
        _ => close::elsewhere(name),
    }
}

/// Why an agent whose session runs in another terminal can't be renamed.
fn elsewhere() -> String {
    "It's running in another terminal: quit it there first".into()
}

/// Why the rename can't take `name`'s session lock: `e`, from `resume::take`.
fn lock_failed(name: &str, e: &std::io::Error) -> String {
    format!(
        "Couldn't take {name}'s session lock: {e}; check that {} can be written",
        store::tilde(&store::status_dir())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::offline;

    #[test]
    fn keeps_a_worktree_created_after_its_ticket_closed_unless_git_just_made_it_for_it() {
        let project: store::Project =
            serde_json::from_value(serde_json::json!({ "name": "acme", "repo": "/src/acme" }))
                .unwrap();
        let mut app = offline(store::Saved { projects: vec![project], ..Default::default() });
        let created = |made| worktree::Created {
            path: PathBuf::from("/src/acme-ENG-52"),
            branch: "ENG-52".into(),
            note: None,
            stacked: false,
            made,
            branch_made: false,
        };
        let kept = "ENG-52 closed while its worktree was being created. Kept /src/acme-ENG-52";
        let repo = || PathBuf::from("/src/acme");
        // The folder already was the branch's worktree: someone else's, so it stays.
        assert_eq!(
            app.created_after_close(repo(), "ENG-52".into(), created(false), false).as_deref(),
            Some(kept)
        );
        // `--keep-worktree`.
        assert_eq!(
            app.created_after_close(repo(), "ENG-52".into(), created(true), true).as_deref(),
            Some(kept)
        );
        // Its project was deleted, which keeps worktrees.
        app.projects.clear();
        assert_eq!(
            app.created_after_close(repo(), "ENG-52".into(), created(true), false).as_deref(),
            Some(kept)
        );
        assert!(app.removing.is_empty(), "nothing to remove");
    }

    #[test]
    fn says_what_became_of_a_worktree_created_after_its_ticket_closed() {
        use crate::close::Worktree;
        let path = PathBuf::from("/src/acme-ENG-52");
        assert_eq!(
            closed_while_created(
                "ENG-52",
                &Worktree::Removed("Removed /src/acme-ENG-52 and branch ENG-52".into())
            ),
            "ENG-52 closed while its worktree was being created. Removed /src/acme-ENG-52 and branch ENG-52"
        );
        assert_eq!(
            closed_while_created(
                "ENG-52",
                &Worktree::Kept(path.clone(), "it has 1 unpushed commit".into())
            ),
            "ENG-52 closed while its worktree was being created. Kept /src/acme-ENG-52: it has 1 unpushed commit"
        );
        assert_eq!(
            closed_while_created("ENG-52", &Worktree::Asked(path)),
            "ENG-52 closed while its worktree was being created. Kept /src/acme-ENG-52"
        );
    }
}
