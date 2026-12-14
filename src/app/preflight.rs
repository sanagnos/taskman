//! A sandboxed session's start: its preflight (`sandbox::preflight`) on a worker, with the
//! session's claim held, and what its reply does. Each run has a number, kept with the claim on
//! the ticket (`Pending`): a reply whose number isn't the ticket's run's is dropped, as one from
//! before its project's settings were saved, or from before the ticket closed and was added
//! again (a new ticket has no run).

use super::sync::Msg;
use super::{AgentState, App, Id};
use crate::sandbox::preflight::{Checked, Snapshot};
use crate::session::End;
use crate::{resume, store, untrusted};
use std::path::PathBuf;

/// The preflight a ticket's start waits for: its number, and the session's claim, held until it
/// answers.
pub(in crate::app) struct Pending {
    pub(in crate::app) n: u64,
    _hold: resume::Hold,
}

/// What a preflight answers (`Msg::Preflight`): its ticket and number, and what it found.
pub(in crate::app) struct Reply {
    pub(in crate::app) id: Id,
    pub(in crate::app) n: u64,
    pub(in crate::app) checked: Checked,
}

/// What a test's preflight answers in place of the machine's (`App::preflight`).
pub(in crate::app) type Preflighter = dyn Fn(&Snapshot) -> Checked + Send + Sync;

impl App {
    /// Runs ticket `i`'s preflight on a worker, holding its session's claim `hold` meanwhile; the
    /// reply comes back as `Msg::Preflight`. What can't be told from memory alone refuses at once.
    pub(in crate::app) fn start_preflight(&mut self, i: usize, hold: resume::Hold) {
        let snapshot = match self.snapshot(i) {
            Ok(s) => s,
            Err(why) => return self.refuse_start(i, &why),
        };
        self.preflights += 1;
        let n = self.preflights;
        let id: Id = (self.tickets[i].t.repo.clone(), self.tickets[i].t.key.clone());
        self.tickets[i].preflight = Some(Pending { n, _hold: hold });
        let run = self.preflight.clone();
        let again = id.clone();
        self.reporter().spawn(
            format!("checking {}'s sandbox", untrusted::line(&snapshot.name)),
            move || Msg::Preflight(Reply { id, n, checked: run(&snapshot) }),
            move |e| {
                let checked = Checked { temp: None, verdict: Err(e) };
                Msg::Preflight(Reply { id: again, n, checked })
            },
        );
    }

    /// What ticket `i`'s preflight judges, from the TUI's state: Err when that alone refuses.
    fn snapshot(&self, i: usize) -> Result<Snapshot, String> {
        let t = &self.tickets[i].t;
        let p = self.project_of(t).ok_or("its project is gone")?;
        let project = &self.projects[p];
        let record = t.clone_id.as_deref().and_then(|id| self.clones.iter().find(|r| r.id == id));
        let mut clones = Vec::new();
        for r in &self.clones {
            clones.extend([r.path.clone(), r.real.clone()]);
        }
        clones.dedup();
        let accounts = (project.tracker.as_ref())
            .and_then(|tr| self.config.account_for(tr))
            .and_then(|a| self.config.accounts[a].token.trim().strip_prefix("env:"))
            .map(str::trim)
            .filter(|name| store::is_env_name(name))
            .map(String::from);
        let guarded = crate::hook::Guarded::current();
        let mut own = guarded.folders;
        own.extend(guarded.files);
        own.extend(guarded.secret);
        own.extend([store::Cli::Claude.home(), store::Cli::Codex.home()]);
        let claude_home = store::Cli::Claude.home();
        let claude_json = match std::env::var_os("CLAUDE_CONFIG_DIR") {
            Some(dir) if !cfg!(test) => PathBuf::from(dir).join(".claude.json"),
            _ if cfg!(test) => claude_home.join(".claude.json"),
            _ => store::home().join(".claude.json"),
        };
        let env = std::env::vars_os()
            .filter(|(k, _)| !super::launch::NESTED_ENV.iter().any(|n| k == n) && k != "TMUX")
            .collect();
        Ok(Snapshot {
            name: self.qualified(t),
            cli: t.cli,
            repo: project.repo.clone(),
            inside: project.worktrees.inside,
            cwd: t.cwd.clone(),
            clone_id: t.clone_id.clone(),
            record: record.cloned(),
            clones,
            readable: project.sandbox_readable.clone(),
            hosts: project.sandbox_hosts.clone(),
            fresh: self.resumes(t).is_none(),
            accounts: accounts.into_iter().collect(),
            write: crate::sandbox::WriteList::new(&self.clones),
            env,
            home: store::home(),
            claude_home,
            claude_json,
            own,
            exe: std::env::current_exe().map_err(|e| format!("taskman can't find itself: {e}"))?,
        })
    }

    /// Applies a preflight's reply: the claim goes, the session's temporary folder is saved on its
    /// record, and its pane says why it didn't start. One that isn't its ticket's run is dropped,
    /// and a folder it made that no record names is deleted.
    pub(in crate::app) fn preflown(&mut self, reply: Reply) {
        let Reply { id, n, checked } = reply;
        let i = self.tickets.iter().position(|tv| tv.t.is(&id.0, &id.1));
        let ours = i.and_then(|i| self.tickets[i].preflight.as_ref()).is_some_and(|p| p.n == n);
        let record = i.and_then(|i| {
            let id = self.tickets[i].t.clone_id.as_deref()?;
            self.clones.iter().position(|r| r.id == id)
        });
        let (Some(i), true) = (i, ours) else {
            if let Some((_, name)) = checked.temp {
                let named = |r: &crate::clone::Record| r.temp.as_deref() == Some(name.as_str());
                if !self.clones.iter().any(named) {
                    self.discard_temp(name);
                }
            }
            return;
        };
        self.tickets[i].preflight = None;
        if let (Some((_, name)), Some(r)) = (checked.temp, record)
            && let Err(why) = self.save_temp(r, name)
        {
            return self.refuse_start(i, &why);
        }
        match checked.verdict {
            Err(why) => self.refuse_start(i, &why),
            // The launch it's built from is still to come.
            Ok(_) => {
                self.refuse_start(i, "its checks passed, but sandboxed sessions can't start yet");
            }
        }
    }

    /// Saves `name`, the session's temporary folder, on record `r`, and deletes the one
    /// it replaces; Err, with the new one deleted, when that can't be saved.
    fn save_temp(&mut self, r: usize, name: String) -> Result<(), String> {
        if self.clones[r].temp.as_deref() == Some(name.as_str()) {
            return Ok(());
        }
        let old = self.clones[r].temp.replace(name.clone());
        if let Err(e) = self.try_save() {
            self.clones[r].temp = old;
            self.discard_temp(name);
            return Err(format!("its temporary folder can't be saved: {e}"));
        }
        if let Some(old) = old {
            self.discard_temp(old);
        }
        Ok(())
    }

    /// Deletes session folder `name`, in whichever noted root holds it (`temp::discard`).
    fn discard_temp(&self, name: String) {
        let places = crate::sandbox::temp::Places::here();
        crate::sandbox::temp::discard(places.state, places.parent, name);
    }

    /// Ticket `i`'s pane says its start was refused, and why; a toast points there from another
    /// ticket.
    pub(in crate::app) fn refuse_start(&mut self, i: usize, why: &str) {
        let tv = &mut self.tickets[i];
        tv.end = Some(End::StartFailed(format!("Sandbox: {why}")));
        tv.status.state = AgentState::Exited;
        tv.status.seen = i == self.sel;
        if i != self.sel {
            let msg = format!("{}'s sandboxed session didn't start", tv.t.display());
            self.error(msg);
        }
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Drops the preflights under way for project `repo`'s tickets, whose settings changed: each
    /// lets go of its claim, its reply is dropped, and its start is tried again.
    pub(in crate::app) fn drop_preflights(&mut self, repo: &std::path::Path) {
        for tv in self.tickets.iter_mut().filter(|tv| tv.t.repo == repo) {
            if tv.preflight.take().is_some() {
                tv.start = true;
            }
        }
    }
}
