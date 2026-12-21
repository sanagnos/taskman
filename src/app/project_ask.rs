//! The TUI's side of `taskman project add` (`project.rs` is the command): a project a session, or
//! the user's shell, asked for. Its folder is looked at on a thread when the request comes, and
//! again once the user approves it: a session chose the folder, so a look may hang. It's checked
//! as the project form checks one, after each look and as its dialog opens; what the last check
//! finds must be what the dialog showed, and that is what's added.

use super::projects::{
    FirstAgent, Looked, NewProject, NotNew, look_within, name_taken, new_project,
};
use super::sync::Msg;
use super::{AgentAsk, App, Asking};
use crate::store::{self, Project};
use crate::{add, untrusted, util};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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

/// How long git gets to say which repository a folder is in: a session chose the folder, and its
/// configuration can hold git up on purpose.
pub(crate) const GIT_LIMIT: Duration = Duration::from_secs(8);
/// How long a look at a folder may take before taskman gives up on it: past git's own limit, so
/// this is for a file system that hangs, whose calls nothing can stop.
const LOOK_LIMIT: Duration = Duration::from_secs(10);
/// How long the look after an approval may take before the user is told what they're waiting for.
const SOON: Duration = Duration::from_secs(1);
/// How many looks given up on may still hang before no more are started: each keeps a thread.
const STUCK: usize = 3;

/// The looks at the folders requests name, on a thread each and one at a time, so requests are
/// answered in the order they came.
pub(super) struct Looks {
    waiting: VecDeque<Asked>,
    running: Option<Look>,
    /// The threads of looks given up on.
    stuck: Vec<JoinHandle<()>>,
    /// The latest look's number: a late answer to one given up on is told by it, and dropped.
    last: u64,
    /// `look_within`, and `LOOK_LIMIT`; tests put others here.
    pub(super) look: fn(&Path, Duration) -> Result<Looked, String>,
    pub(super) limit: Duration,
}

/// A request whose folder is looked at: as it comes, or once the user approved what `shown` says.
struct Asked {
    id: String,
    req: add::Request,
    closed: bool,
    shown: Option<ProjectAsk>,
}

struct Look {
    asked: Asked,
    began: Instant,
    thread: JoinHandle<()>,
    /// Whether the user was told it takes a while.
    said: bool,
}

impl Default for Looks {
    fn default() -> Self {
        Looks {
            waiting: VecDeque::new(),
            running: None,
            stuck: Vec::new(),
            last: 0,
            look: look_within,
            limit: LOOK_LIMIT,
        }
    }
}

impl Looks {
    /// Whether every request taken has been looked at.
    #[cfg(test)]
    pub(super) fn done(&self) -> bool {
        self.running.is_none() && self.waiting.is_empty()
    }

    /// How many looks given up on still hang.
    #[cfg(test)]
    pub(super) fn stuck(&self) -> usize {
        self.stuck.iter().filter(|t| !t.is_finished()).count()
    }

    /// Puts the running look's start at `at`.
    #[cfg(test)]
    pub(super) fn began(&mut self, at: Instant) {
        self.running.as_mut().unwrap().began = at;
    }

    /// Whether a project the user approved is looked at again before it's added. No other dialog
    /// opens meanwhile, so the next one is asked about knowing what this one added.
    pub(super) fn approving(&self) -> bool {
        let running = self.running.as_ref().map(|l| &l.asked);
        running.into_iter().chain(&self.waiting).any(|a| a.shown.is_some())
    }

    /// The requests not looked at yet, for a quit, which drops them.
    pub(super) fn drain(&mut self) -> Vec<(String, add::Request)> {
        let running = self.running.take().map(|l| l.asked);
        running.into_iter().chain(self.waiting.drain(..)).map(|a| (a.id, a.req)).collect()
    }
}

/// Refuses a project's name that wouldn't show as it is: the dialog shows what's saved, so a name
/// with characters that don't show, or that clean to another, isn't one to approve.
pub fn check_project_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("give the project a name with letters in it".into());
    }
    if untrusted::line(name) != name || untrusted::seen(name) != name {
        return Err("the project's name has characters that don't show, or spaces in a row; \
                    give it another with --name"
            .into());
    }
    Ok(())
}

/// Refuses a role too long for the dialog to show whole: it goes into a system prompt, so the
/// user must be able to read all they approve.
pub fn check_role(role: &str) -> Result<(), String> {
    let long = role.chars().count();
    if long > add::ROLE_SHOWN {
        return Err(format!(
            "the role is {long} characters, more than the {} taskman shows whole; put the rest in \
             a file the agent can read",
            add::ROLE_SHOWN
        ));
    }
    Ok(())
}

/// The project a request for the folder looked at adds beside `projects`. Err says why it can't
/// be added; to a session (`from_session`) without naming another project or what belongs to one.
fn wanted_project(
    projects: &[Project],
    at: &Looked,
    name: Option<&str>,
    from_session: bool,
) -> Result<NewProject, String> {
    let folder = untrusted::path(&at.repo);
    let refused = |e: NotNew| match e {
        _ if !from_session => e.to_string(),
        NotNew::Already(_) => format!("{folder} is already a project in taskman"),
        NotNew::NameTaken(_) => {
            "another project has that name; give it another with --name".to_string()
        }
        // Its reason names the clone, which is another session's.
        NotNew::Clone(_) => {
            format!("{folder} is too near a sandboxed session's own clone; pick another folder")
        }
        NotNew::Folder(why) => why,
    };
    let new = new_project(projects, at, name).map_err(refused)?;
    check_project_name(&new.name)?;
    // A name saved with characters that don't show looks like this one too.
    let alike = projects.iter().find(|p| untrusted::seen(&p.name) == new.name);
    alike.map_or(Ok(()), |p| Err(refused(name_taken(&untrusted::line(&p.name)))))?;
    Ok(new)
}

/// The same for the command, by the projects as saved: with taskman closed nobody else says so
/// before it next starts.
pub fn check_project(
    projects: &[Project],
    at: &Looked,
    name: Option<&str>,
    from_session: bool,
) -> Result<(), String> {
    wanted_project(projects, at, name, from_session).map(|_| ())
}

/// What `req` asks for, by itself. The command checks these too, but anything can write to the
/// inbox.
fn wanted(req: &add::Request) -> Result<add::Wanted<'_>, String> {
    let (Some(wanted), 1) = (req.project(), req.items.len()) else {
        return Err("a request adds one project, and nothing else with it".into());
    };
    if wanted.agent.is_some_and(|a| store::slug(a).is_empty()) {
        return Err("use letters or digits in the agent's name".into());
    }
    if wanted.role.is_some() && wanted.agent.is_none() {
        return Err("a role is for an agent, and the request names none".into());
    }
    wanted.role.map_or(Ok(()), check_role)?;
    wanted.name.map_or(Ok(()), check_project_name)?;
    Ok(wanted)
}

impl App {
    /// Takes a `taskman project add` request, and has its folder looked at (`folder_looked_at`).
    /// `closed`: queued while taskman was.
    pub(super) fn project_requested(&mut self, id: String, req: add::Request, closed: bool) {
        if let Err(e) = wanted(&req) {
            self.project_refused(&id, &req, e);
            return;
        }
        self.looks.waiting.push_back(Asked { id, req, closed, shown: None });
        self.look_next();
    }

    /// Starts the next look, if none runs.
    fn look_next(&mut self) {
        while self.looks.running.is_none()
            && let Some(asked) = self.looks.waiting.pop_front()
        {
            self.looks.stuck.retain(|t| !t.is_finished());
            if self.looks.stuck.len() >= STUCK {
                let why = "taskman still waits on other folders that don't answer, such as on a \
                           network drive that's gone; ask again once they do, or restart taskman";
                self.looked_at(asked, Err(why.into()));
                continue;
            }
            self.looks.last += 1;
            let (n, look, folder) = (self.looks.last, self.looks.look, asked.req.repo.clone());
            let limit = GIT_LIMIT.min(self.looks.limit);
            let thread = self.reporter().spawn(
                format!("looking at {}", untrusted::path(&folder)),
                move || Msg::Looked(n, look(&folder, limit)),
                move |e| Msg::Looked(n, Err(e)),
            );
            let began = Instant::now();
            self.looks.running = Some(Look { asked, began, thread, said: false });
        }
    }

    /// Look `n` is done. One given up on by now changes nothing.
    pub(super) fn folder_looked_at(&mut self, n: u64, found: Result<Looked, String>) {
        if self.looks.last != n {
            return;
        }
        let Some(look) = self.looks.running.take() else { return };
        self.looked_at(look.asked, found);
        self.look_next();
    }

    /// Gives up on a look that hangs, and says so of one the user waits for that takes a while.
    /// Run on each status poll.
    pub(super) fn watch_looks(&mut self) {
        let Some(look) = &mut self.looks.running else { return };
        let (took, folder) = (look.began.elapsed(), untrusted::path(&look.asked.req.repo));
        if took >= self.looks.limit {
            let Some(look) = self.looks.running.take() else { return };
            self.looks.stuck.push(look.thread);
            self.looked_at(look.asked, Err(format!("{folder} didn't answer in time")));
            self.look_next();
        } else if took >= SOON && look.asked.shown.is_some() && !look.said {
            look.said = true;
            self.toast(format!("Checking {folder} again before it's added…"));
        }
    }

    /// Goes on with a request whose folder was looked at: refused when it can't be a project,
    /// else asked about, or added when nobody has to be asked or the user just approved it.
    /// Approved, a folder, name or repository that isn't what the dialog showed is refused.
    fn looked_at(&mut self, asked: Asked, found: Result<Looked, String>) {
        self.dirty.store(true, Ordering::Relaxed);
        let Asked { id, req, closed, shown } = asked;
        let found = found.and_then(|at| self.project_asked(&req, &at).map(|ask| (ask, at)));
        let Some(shown) = shown else {
            match found {
                Err(e) => self.project_refused(&id, &req, e),
                Ok((_, at)) if req.asks_for_project() => {
                    self.asking.push_back(Asking { id, req, closed, folder: Some(at) });
                }
                Ok((ask, _)) => self.add_asked(&id, &req, ask, closed),
            }
            return;
        };
        let why = match found {
            Ok((now, _)) if now.same(&shown) => return self.add_asked(&id, &req, now, closed),
            Ok(_) => {
                let folder = untrusted::path(shown.folder());
                format!("{folder} isn't as it was when the user was asked")
            }
            Err(e) => e,
        };
        self.error(format!("Project not added: {}", super::inbox::toast_line(&why)));
        add::reply(&id, &req, &[add::Line::err(format!("{why}; nothing was added"))]);
    }

    /// The project `req` asks for, whose folder is as `at` says. Looks at nothing on disk but
    /// taskman's own state, so a dialog can be opened with it.
    pub(super) fn project_asked(
        &self,
        req: &add::Request,
        at: &Looked,
    ) -> Result<ProjectAsk, String> {
        let name = wanted(req)?.name;
        // The command resolved it a moment ago, so a link in it has changed since.
        if at.repo != req.repo {
            return Err(format!(
                "{} leads to {} now; run it again with that path if it's the one you mean",
                untrusted::path(&req.repo),
                untrusted::path(&at.repo)
            ));
        }
        let new = wanted_project(&self.projects, at, name, req.from.is_some())?;
        Ok(ProjectAsk { new, git: at.git, seen: false, read: (0, 0) })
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

    /// The user's answer to the dialog for a project. Approved, its folder is looked at again,
    /// before any other's, and it's added if it's still what the dialog showed (`looked_at`).
    pub(super) fn answer_project(&mut self, ask: AgentAsk, shown: ProjectAsk, yes: bool) {
        let AgentAsk { id, req, closed, .. } = ask;
        if yes {
            self.looks.waiting.push_front(Asked { id, req, closed, shown: Some(shown) });
            self.look_next();
            return;
        }
        let folder = untrusted::path(shown.folder());
        let why = format!("the user declined the project in {folder}; nothing was added");
        add::reply(&id, &req, &[add::Line::err(why)]);
        self.toast(format!("Declined the project in {folder} from {}", who(&req)));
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
