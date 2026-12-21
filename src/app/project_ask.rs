//! The TUI's side of `taskman project add` (`project.rs` is the command): a project a session, or
//! the user's shell, asked for. It's checked as the project form checks one, when the request
//! comes, again as its dialog opens and again as the user approves it; what the last check finds
//! must be what the dialog showed, and that is what's added.

use super::projects::{FirstAgent, NewProject, NotNew, apart_from_clones};
use super::{AgentAsk, App};
use crate::{add, github, store, untrusted, util};
use std::path::Path;
use std::sync::atomic::Ordering;

/// What the dialog for a project asks the user to approve.
#[derive(Clone, Debug)]
pub struct ProjectAsk {
    new: NewProject,
    /// Whether the folder is a git repository.
    pub git: bool,
    /// Whether every row of the folder has been on screen: Enter approves nothing before.
    pub seen: bool,
    /// How many of its rows have been, from the first on, in a dialog this many columns wide.
    read: (usize, usize),
}

impl ProjectAsk {
    pub fn folder(&self) -> &Path {
        &self.new.repo
    }

    pub fn name(&self) -> &str {
        &self.new.name
    }

    /// Notes that `rows` of the dialog's body, `width` columns wide, are on screen, the folder
    /// being the first `folder` of them. Rows jumped over, to the end say, aren't seen, and a
    /// new width breaks the path elsewhere, so it's read again.
    pub fn drawn(&mut self, rows: std::ops::Range<usize>, folder: usize, width: usize) {
        if self.read.1 != width {
            self.read = (0, width);
        }
        if rows.start <= self.read.0 {
            self.read.0 = self.read.0.max(rows.end);
        }
        self.seen |= self.read.0 >= folder;
    }

    /// One to draw, whose folder isn't there.
    #[cfg(test)]
    pub fn mock(folder: &str, name: &str, git: bool) -> Self {
        let new = NewProject { repo: folder.into(), name: name.into() };
        ProjectAsk { new, git, seen: false, read: (0, 0) }
    }

    /// Whether `other` is the same project to add, seen or not.
    fn same(&self, other: &ProjectAsk) -> bool {
        self.new == other.new && self.git == other.git
    }
}

/// Refuses a project's name that wouldn't show as it is: the dialog shows what's saved, so a name
/// with characters that don't show, or that clean to another, isn't one to approve.
pub fn check_project_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("give the project a name with letters in it".into());
    }
    if untrusted::line(name) != name {
        return Err("the project's name has characters that don't show, or spaces in a row; give it another with --name".into());
    }
    Ok(())
}

impl App {
    /// Takes a `taskman project add` request: refused at once when the folder can't be a project,
    /// else asked about, or added when nobody has to be asked. `closed`: queued while taskman was.
    pub(super) fn project_requested(&mut self, id: String, req: add::Request, closed: bool) {
        match self.project_asked(&req) {
            Err(e) => self.project_refused(&id, &req, e),
            Ok(_) if req.asks_for_project() => self.asking.push_back((id, req, closed)),
            Ok(ask) => self.add_asked(&id, &req, ask, closed),
        }
    }

    /// The project `req` asks for, checked now. Err says why it can't be added, to a session
    /// without naming another project or what belongs to one.
    pub(super) fn project_asked(&self, req: &add::Request) -> Result<ProjectAsk, String> {
        // The command sends one alone, but anything can write to the inbox.
        let (Some(wanted), 1) = (req.project(), req.items.len()) else {
            return Err("a request adds one project, and nothing else with it".into());
        };
        if wanted.agent.is_some_and(|a| store::slug(a).is_empty()) {
            return Err("use letters or digits in the agent's name".into());
        }
        if wanted.role.is_some() && wanted.agent.is_none() {
            return Err("a role is for an agent, and the request names none".into());
        }
        if let Some(name) = wanted.name {
            check_project_name(name)?;
        }
        let folder = untrusted::path(&req.repo);
        let new = self.check_new_project(&req.repo, wanted.name).map_err(|e| {
            match (&req.from, &e) {
                (None, _) => e.to_string(),
                (Some(_), NotNew::Already(_)) => {
                    format!("{folder} is already a project in taskman")
                }
                (Some(_), NotNew::NameTaken(_)) => {
                    "another project has that name; give it another with --name".into()
                }
                // Its reason names the clone, which is another session's.
                (Some(_), NotNew::Folder(_)) if apart_from_clones(&req.repo).is_err() => {
                    format!(
                        "{folder} is too near a sandboxed session's own clone; pick another folder"
                    )
                }
                (Some(_), NotNew::Folder(why)) => why.clone(),
            }
        })?;
        // The command resolved it a moment ago, so a link in it has changed since.
        if new.repo != req.repo {
            return Err(format!(
                "{folder} leads to {} now; run it again with that path if it's the one you mean",
                untrusted::path(&new.repo)
            ));
        }
        check_project_name(&new.name)?;
        let git = github::main_checkout(&new.repo).is_some();
        Ok(ProjectAsk { new, git, seen: false, read: (0, 0) })
    }

    /// Says a project wasn't added, `why`: to the command, or to the user when it has stopped
    /// waiting.
    pub(super) fn project_refused(&mut self, id: &str, req: &add::Request, why: String) {
        if add::queued(req, util::now()) {
            self.error(format!(
                "{} asked for a project: {}",
                who(req),
                super::inbox::toast_line(&why)
            ));
        }
        add::reply(id, req, &[add::Line::err(why)]);
    }

    /// The user's answer to the dialog for a project. Approved, it's checked again: a folder,
    /// name or repository that isn't what the dialog showed is refused, not added.
    pub(super) fn answer_project(&mut self, ask: AgentAsk, shown: &ProjectAsk, yes: bool) {
        let AgentAsk { id, req, closed, .. } = ask;
        let folder = untrusted::path(shown.folder());
        if !yes {
            let why = format!("the user declined the project in {folder}; nothing was added");
            add::reply(&id, &req, &[add::Line::err(why)]);
            self.toast(format!("Declined the project in {folder} from {}", who(&req)));
            return;
        }
        let why = match self.project_asked(&req) {
            Ok(now) if now.same(shown) => return self.add_asked(&id, &req, now, closed),
            Ok(_) => format!("{folder} isn't as it was when the user was asked"),
            Err(e) => e,
        };
        self.error(format!("Project not added: {}", super::inbox::toast_line(&why)));
        add::reply(&id, &req, &[add::Line::err(format!("{why}; nothing was added"))]);
    }

    /// Adds the project `ask`, checked just now, with the agent `req` names, and answers.
    fn add_asked(&mut self, id: &str, req: &add::Request, ask: ProjectAsk, closed: bool) {
        let wanted = req.project();
        let agent = wanted.and_then(|w| {
            let role = w.role.map(String::from);
            w.agent.map(|name| FirstAgent { name, cli: req.cli, role })
        });
        let (folder, name) = (untrusted::path(ask.folder()), untrusted::line(ask.name()));
        let added = match self.add_new_project(ask.new, agent, false) {
            Ok(added) => added,
            Err(e) => {
                self.error(format!("Project not added: {}", super::inbox::toast_line(&e)));
                add::reply(id, req, &[add::Line::err(e)]);
                return;
            }
        };
        let mut lines = vec![add::Line::ok(format!("Added project {name}, in {folder}"))];
        let mut what = format!("project {name}");
        if let Some(i) = added {
            // The user said yes to its session in the dialog.
            self.ask_for(i);
            self.tickets[i].start = true;
            lines.push(add::Line::ok(self.added_agent(i, &name)));
            what += &format!(" with ✦ {}", self.tickets[i].t.display());
        }
        if req.from.is_some() {
            lines.push(add::Line::ok(
                "This session keeps to its own project: its taskman commands don't reach the new one",
            ));
        }
        add::reply(id, req, &lines);
        let queued = if closed { " while taskman was closed" } else { "" };
        self.toast(match &req.from {
            Some(_) => format!("{} added {what}{queued}", who(req)),
            None => format!("Added {what}{queued}"),
        });
        self.dirty.store(true, Ordering::Relaxed);
    }
}

/// Who asks, for a toast.
fn who(req: &add::Request) -> String {
    req.from.as_deref().map_or("taskman project add".into(), untrusted::line)
}
