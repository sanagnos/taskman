//! A sandboxed session's start: its preflight (`sandbox::preflight`) on a worker, with the
//! session's claim held, and what its reply does. Each run has a number, kept with the claim on
//! the ticket (`Pending`): a reply whose number isn't the ticket's run's is dropped, as one from
//! before its project's settings were saved, or from before the ticket closed and was added
//! again (a new ticket has no run).

use super::launch::Given;
use super::sync::Msg;
use super::{AgentState, App, Id};
use crate::clone::Record;
use crate::sandbox::preflight::{Policy, Snapshot};
use crate::session::End;
use crate::{resume, store, untrusted};
use std::path::{Path, PathBuf};

/// The preflight a ticket's start waits for: its number, and the session's claim, held until it
/// answers.
pub(in crate::app) struct Pending {
    pub(in crate::app) n: u64,
    hold: resume::Hold,
    /// The start is a wake's (`TicketView::woken`), which its session is started as.
    woken: bool,
    basis: Basis,
}

impl Pending {
    /// Its claim, the run left to answer to no one.
    pub(in crate::app) fn into_hold(self) -> resume::Hold {
        self.hold
    }
}

/// What a preflight answers (`Msg::Preflight`): its ticket and number, and its verdict.
pub(in crate::app) struct Reply {
    pub(in crate::app) id: Id,
    pub(in crate::app) n: u64,
    pub(in crate::app) checked: Result<Policy, String>,
}

/// Why a clone's ticket doesn't start once its project's Sandbox is off: its session runs only
/// sandboxed, in its clone.
const OFF_WITH_CLONE: &str = "Sandbox is off for its project, and its session works in a clone, \
                              which runs only sandboxed: turn Sandbox back on, or close the \
                              ticket (the clone's work is kept)";

/// How long a preflight may take: one that hasn't answered by then, held up by a drive that doesn't
/// answer or a command that hangs, refuses the start, never lets it through unchecked, and its
/// answer is dropped.
pub(in crate::app) const LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// What a test's preflight answers in place of the machine's (`App::preflight`).
pub(in crate::app) type Preflighter = dyn Fn(&Snapshot) -> Result<Policy, String> + Send + Sync;

/// What a test's check at launch answers in place of the disk's (`App::at_launch`).
pub(in crate::app) type AtLaunch = dyn Fn(&Record, &Policy) -> Result<(), String> + Send + Sync;

/// What a run judged that the TUI can change while it runs, which must still be so when it
/// answers, or it runs again: every clone's folder (the write list), the other checkouts and
/// worktrees no mount may show, and the accounts' variables it holds.
#[derive(Debug, PartialEq)]
pub(in crate::app) struct Basis {
    clones: Vec<PathBuf>,
    others: Vec<PathBuf>,
    accounts: Vec<String>,
}

impl Basis {
    fn of(s: &Snapshot) -> Basis {
        Basis { clones: s.clones.clone(), others: s.others.clone(), accounts: s.accounts.clone() }
    }
}

impl App {
    /// Runs ticket `i`'s preflight on a worker, holding its session's claim `hold` meanwhile; the
    /// reply comes back as `Msg::Preflight`. What can't be told from memory alone refuses at once.
    pub(in crate::app) fn start_preflight(&mut self, i: usize, hold: resume::Hold, woken: bool) {
        let snapshot = match self.snapshot(i) {
            Ok(s) => s,
            Err(why) => return self.refuse_start(i, &why),
        };
        self.preflights += 1;
        let n = self.preflights;
        let id: Id = (self.tickets[i].t.repo.clone(), self.tickets[i].t.key.clone());
        let basis = Basis::of(&snapshot);
        self.tickets[i].preflight = Some(Pending { n, hold, woken, basis });
        let run = self.preflight.clone();
        let limit = self.preflight_limit;
        let report = self.reporter();
        let tx = self.tx.clone();
        let what = format!("checking {}'s sandbox", untrusted::line(&snapshot.name));
        std::thread::spawn(store::job(move || {
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            std::thread::spawn(store::job(move || {
                let _ = done_tx.send(report.reported(&what, || run(&snapshot)).and_then(|c| c));
            }));
            let checked = done_rx.recv_timeout(limit).unwrap_or_else(|_| {
                Err(format!(
                    "checking its sandbox took over {} seconds, held up by a drive or a program \
                     that doesn't answer; press Enter to try again",
                    limit.as_secs()
                ))
            });
            let _ = tx.send(Msg::Preflight(Box::new(Reply { id, n, checked })));
        }));
    }

    /// What ticket `i`'s preflight judges, from the TUI's state: Err when that alone refuses.
    fn snapshot(&self, i: usize) -> Result<Snapshot, String> {
        let t = &self.tickets[i].t;
        let p = self.project_of(t).ok_or("its project is gone")?;
        let project = &self.projects[p];
        if t.clone_id.is_some() && !project.sandboxed {
            return Err(OFF_WITH_CLONE.into());
        }
        if t.agent.is_some() {
            return Err(format!(
                "agents don't run sandboxed: turn Sandbox off in the project's settings ({} ,) \
                 to start it",
                crate::keys::prefix()
            ));
        }
        let record = t.clone_id.as_deref().and_then(|id| self.clones.iter().find(|r| r.id == id));
        let mut clones = Vec::new();
        for r in &self.guards() {
            clones.extend([r.path.clone(), r.real.clone()]);
        }
        clones.dedup();
        let others = self.not_shown(i);
        // Every account's, whatever its project: the TUI's environment holds them all, and the
        // session inherits it.
        let accounts: Vec<String> = (self.config.accounts.iter())
            .filter_map(|a| a.token.trim().strip_prefix("env:"))
            .map(str::trim)
            .filter(|name| store::is_env_name(name))
            .map(String::from)
            .collect();
        let guarded = crate::hook::Guarded::current();
        let mut own = guarded.folders;
        own.extend(guarded.files);
        own.extend(guarded.secret);
        own.extend([store::Cli::Claude.home(), store::Cli::Codex.home()]);
        let claude_home = store::Cli::Claude.home();
        // The CLI's own file is in `CLAUDE_CONFIG_DIR`, else the home folder; under another
        // name for another login (custom, staging, local), which a settings `env` block can pick
        // as well as the environment; and an older CLI's is moved from `.config.json` in its own
        // folder. Each that's there is checked.
        let folder = match std::env::var_os("CLAUDE_CONFIG_DIR") {
            Some(dir) if !cfg!(test) => PathBuf::from(dir),
            _ if cfg!(test) => claude_home.clone(),
            _ => store::home(),
        };
        let mut claude_json = vec![folder.join(".claude.json")];
        for login in ["custom", "staging", "local"] {
            claude_json.push(folder.join(format!(".claude-{login}-oauth.json")));
        }
        claude_json.push(claude_home.join(".config.json"));
        let env = std::env::vars_os()
            .filter(|(k, _)| !super::launch::NESTED_ENV.iter().any(|n| k == n) && k != "TMUX")
            .collect();
        Ok(Snapshot {
            name: self.qualified(t),
            cli: t.cli,
            program: t.cli.program(),
            repo: project.repo.clone(),
            inside: project.worktrees.inside,
            cwd: t.cwd.clone(),
            clone_id: t.clone_id.clone(),
            record: record.cloned(),
            held: self.held_why(t),
            clones,
            others,
            projects: (self.projects.iter())
                .filter(|o| o.repo != project.repo)
                .map(|o| (o.name.clone(), o.repo.clone()))
                .collect(),
            readable: project.sandbox_readable.clone(),
            hosts: project.sandbox_hosts.clone(),
            links: (project.sandbox_links.iter())
                .map(|(n, t)| (std::ffi::OsString::from(n), PathBuf::from(t)))
                .collect(),
            accounts,
            write: crate::sandbox::WriteList::new(&self.guards()),
            env,
            home: store::home(),
            claude_home,
            claude_json,
            own,
            exe: std::env::current_exe().map_err(|e| format!("taskman can't find itself: {e}"))?,
        })
    }

    /// The folders other than its clone that ticket `i`'s session is never shown, by a toolchain
    /// folder or "Also readable": every project's checkout, its own included, and every ticket's
    /// worktree, whatever its project, made or being made (where it's made, or will be).
    /// Clones are among the snapshot's `clones`. Sorted, so a change is told from the order.
    fn not_shown(&self, i: usize) -> Vec<PathBuf> {
        let own = &self.tickets[i].t;
        let mut out: Vec<PathBuf> = self.projects.iter().map(|p| p.repo.clone()).collect();
        for tv in &self.tickets {
            let t = &tv.t;
            if t.is(&own.repo, &own.key) || t.clone_id.is_some() {
                continue;
            }
            if t.cwd != t.repo {
                out.push(t.cwd.clone());
            }
            let Some(pending) = &t.pending_worktree else { continue };
            out.extend(pending.making.iter().chain(&pending.folder).cloned());
            if pending.folder.is_none()
                && let Some(p) = self.project_of(t)
            {
                let format = self.projects[p].worktrees.folder_format();
                out.push(crate::worktree::folder_path(format, &t.repo, &t.key));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Applies a preflight's reply: the session starts from its policy, the claim kept, or its
    /// pane says why it didn't, the claim let go. One that isn't its ticket's run is dropped.
    pub(in crate::app) fn preflown(&mut self, reply: Reply) {
        let Reply { id, n, checked } = reply;
        let i = self.tickets.iter().position(|tv| tv.t.is(&id.0, &id.1));
        let ours = i.and_then(|i| self.tickets[i].preflight.as_ref()).is_some_and(|p| p.n == n);
        let record = i.and_then(|i| {
            let id = self.tickets[i].t.clone_id.as_deref()?;
            self.clones.iter().position(|r| r.id == id)
        });
        let (Some(i), true) = (i, ours) else { return };
        // The claim is kept to the end, and into the session: let go of first, `taskman resume`
        // could take the session before its folder is saved, or in place of this start.
        let Some(Pending { hold, woken, basis, .. }) = self.tickets[i].preflight.take() else {
            return;
        };
        let now = self.snapshot(i).map(|s| Basis::of(&s));
        if now.as_ref() != Ok(&basis) {
            return self.start_preflight(i, hold, woken);
        }
        let policy = match checked {
            Ok(policy) => policy,
            Err(why) => return self.refuse_start(i, &why),
        };
        let repo = self.tickets[i].t.repo.clone();
        self.left_out.insert(repo, policy.left_out.clone());
        self.tickets[i].config_absent = policy.absent.clone();
        let checked = match record {
            Some(r) => told(&self.tickets[i].t, &policy, &self.exe)
                .map_or_else(|| (self.at_launch)(&self.clones[r], &policy), Err),
            None => Err("its clone's record is gone".into()),
        };
        match checked {
            Ok(()) => self.spawn_session(i, hold, woken, Given::Sandbox(&policy), None),
            Err(why) => self.refuse_start(i, &why),
        }
    }
}

/// Why a sandboxed session's hooks couldn't be told what they go by on their command line, if so:
/// a path there that isn't text (`hook::sandboxed_settings_json`, which refuses one as well, should
/// it still get there). Nothing else tells them.
fn told(t: &store::Ticket, policy: &crate::sandbox::Policy, exe: &Path) -> Option<String> {
    let status = store::status_file(&t.repo, &t.key);
    let state = store::state_dir();
    let paths: [&Path; 6] = [&status, &t.repo, &state, &policy.folder, &policy.claude, exe];
    let odd = paths.into_iter().find(|p| p.to_str().is_none())?;
    Some(format!(
        "{} isn't text, which its hooks' command line can't hold: rename or move it",
        untrusted::path(odd)
    ))
}

impl App {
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
    /// lets go of its claim, its reply is dropped, and its start is tried again, unless Sandbox was
    /// turned off, which refuses it: the start was asked for sandboxed, and never goes on
    /// unsandboxed.
    pub(in crate::app) fn drop_preflights(&mut self, repo: &std::path::Path) {
        let on = self.projects.iter().any(|p| p.repo == repo && p.sandboxed);
        for i in 0..self.tickets.len() {
            let tv = &mut self.tickets[i];
            if tv.t.repo != repo || tv.preflight.take().is_none() {
                continue;
            }
            if on {
                tv.start = true;
            } else if tv.t.clone_id.is_some() {
                self.refuse_start(i, OFF_WITH_CLONE);
            } else {
                self.refuse_start(
                    i,
                    "Sandbox was turned off for its project while its start was checked: press \
                     Enter to start it without",
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::acme_app;
    use std::os::unix::ffi::OsStrExt;

    /// What a sandboxed ticket's preflight is told to hide: every project's checkout and the
    /// other tickets' worktrees, but not its own or a clone's ticket's (its clone is among the
    /// clones); and every login's file of the CLI's.
    #[test]
    fn a_snapshot_names_the_other_worktrees_and_every_login_file() {
        let mut app = acme_app();
        let at = |app: &App, key: &str| app.tickets.iter().position(|tv| tv.t.key == key).unwrap();
        let (i, j) = (at(&app, "ENG-52"), at(&app, "ENG-53"));
        app.tickets[j].t.clone_id = Some("0123456789abcdef".into());
        let s = app.snapshot(i).unwrap();
        assert!(!s.others.is_empty());
        assert!(!s.others.contains(&app.tickets[i].t.cwd), "its own");
        assert!(!s.others.contains(&app.tickets[j].t.cwd), "a clone's ticket's");
        assert!(s.others.iter().all(|o| o.starts_with("/src")), "{:?}", s.others);
        for checkout in ["/src/acme", "/src/notes"] {
            assert!(s.others.contains(&PathBuf::from(checkout)), "{checkout}");
        }
        for login in ["custom", "staging", "local"] {
            let name = format!(".claude-{login}-oauth.json");
            assert!(s.claude_json.iter().any(|f| f.ends_with(&name)), "{name}");
        }
    }

    /// `acme_app` with project ops under /opt, whose tickets are ordinary: OPS-1's worktree made
    /// beside its checkout, OPS-2's being made in a folder of its own, and OPS-3's not begun,
    /// which goes beside the checkout. Returns the App and sandboxed ENG-52.
    fn with_ops() -> (App, usize) {
        let mut app = acme_app();
        app.projects[0].sandboxed = true;
        let ops = serde_json::json!({ "name": "ops", "repo": "/opt/ops" });
        app.projects.push(serde_json::from_value(ops).unwrap());
        for (key, cwd, folder) in [
            ("OPS-1", "/opt/ops-OPS-1", None),
            ("OPS-2", "/opt/ops", Some("/srv/wt/OPS-2")),
            ("OPS-3", "/opt/ops", None),
        ] {
            let t = serde_json::json!({ "key": key, "repo": "/opt/ops", "cwd": cwd });
            let mut tv = crate::app::TicketView::new(serde_json::from_value(t).unwrap());
            if cwd == "/opt/ops" {
                let pending = store::PendingWorktree {
                    folder: folder.map(PathBuf::from),
                    ..Default::default()
                };
                tv.t.pending_worktree = Some(pending);
            }
            app.tickets.push(tv);
        }
        let i = app.tickets.iter().position(|tv| tv.t.key == "ENG-52").unwrap();
        (app, i)
    }

    /// Another project's checkout and its tickets' worktrees, made or being made, are never shown
    /// to a sandboxed session, whose mounts never show one: with that project under /opt, the
    /// default /opt toolchain folder is left out, and an "Also readable" folder in its checkout
    /// refuses.
    #[test]
    fn another_projects_checkout_and_worktrees_are_never_shown() {
        let (app, i) = with_ops();
        let others = app.snapshot(i).unwrap().others;
        for want in ["/opt/ops", "/opt/ops-OPS-1", "/srv/wt/OPS-2", "/opt/ops-OPS-3"] {
            assert!(others.contains(&PathBuf::from(want)), "{want}: {others:?}");
        }
        assert!(!others.contains(&app.tickets[i].t.cwd), "its own");
        let p = PathBuf::from;
        let snapshot = app.snapshot(i).unwrap();
        assert!(snapshot.projects.contains(&("ops".into(), p("/opt/ops"))));
        let mut s = crate::sandbox::preflight::tests::snapshot();
        (s.others, s.projects) = (others, snapshot.projects);
        let mut look = crate::sandbox::preflight::tests::machine_look();
        for path in ["/opt", "/opt/ops/docs"] {
            look.seen.insert(p(path), Some(p(path)));
        }
        let policy = crate::sandbox::preflight::judge_machine(&s, &look).unwrap();
        assert!(!policy.toolchains.contains(&p("/opt")), "{:?}", policy.toolchains);
        // Named, with what to do.
        let why = "it holds or is inside project ops's checkout (/opt/ops): move that project \
                   elsewhere to have it shown, or turn Sandbox off";
        assert!(policy.left_out.contains(&(p("/opt"), why.into())), "{:?}", policy.left_out);
        s.readable = vec!["/opt/ops/docs".into()];
        let refused = crate::sandbox::preflight::judge_machine(&s, &look).unwrap_err();
        let said = "Also readable: /opt/ops/docs is, holds or is inside project ops's checkout \
                    (/opt/ops), which a sandboxed session doesn't read: remove it from Also \
                    readable, or move that project elsewhere";
        assert_eq!(refused, said);
    }

    /// A project opened at a linked worktree outside the default folders, whose common repository
    /// is in one (`/opt/repos/ops.git`): the default `/opt` is left out, naming the repository, an
    /// "Also readable" folder that meets it refuses, and with the repository elsewhere `/opt` is
    /// shown. Git folders that couldn't be found refuse the start.
    #[test]
    fn a_linked_projects_git_folders_are_never_shown() {
        use crate::sandbox::preflight::{judge_machine, tests};
        let p = PathBuf::from;
        let mut s = tests::snapshot();
        s.projects = vec![("ops".into(), p("/home/tester/work/ops"))];
        s.others = vec![p("/home/tester/work/ops")];
        let mut look = tests::machine_look();
        for path in ["/opt", "/opt/tools", "/opt/repos", "/opt/repos/ops.git/objects"] {
            look.seen.insert(p(path), Some(p(path)));
        }
        let ops = |at: &str| -> Vec<(String, PathBuf)> {
            let common = PathBuf::from(at);
            // As `git_folders` lists them: the repository, then the worktree's own folder in it.
            vec![("ops".into(), common.clone()), ("ops".into(), common.join("worktrees/ops"))]
        };
        look.gits = Ok(ops("/opt/repos/ops.git"));
        let policy = judge_machine(&s, &look).unwrap();
        assert!(!policy.toolchains.contains(&p("/opt")), "{:?}", policy.toolchains);
        let why = "it holds or is inside project ops's git folder (/opt/repos/ops.git): move that \
                   repository elsewhere to have it shown, or turn Sandbox off";
        assert!(policy.left_out.contains(&(p("/opt"), why.into())), "{:?}", policy.left_out);
        for (readable, ok) in
            [("/opt/tools", true), ("/opt/repos", false), ("/opt/repos/ops.git/objects", false)]
        {
            s.readable = vec![readable.into()];
            let judged = judge_machine(&s, &look);
            assert_eq!(judged.is_ok(), ok, "{readable}: {judged:?}");
            if let Err(why) = judged {
                assert!(why.contains("project ops's git folder (/opt/repos/ops.git)"), "{why}");
            }
        }
        s.readable.clear();
        look.gits = Ok(ops("/srv/repos/ops.git"));
        let policy = judge_machine(&s, &look).unwrap();
        assert!(policy.toolchains.contains(&p("/opt")), "{:?}", policy.left_out);
        look.gits = Err("couldn't find the git folders of the project at /media/ops".into());
        assert!(judge_machine(&s, &look).unwrap_err().contains("/media/ops"));
    }

    /// A worktree another project starts making while a preflight runs is a change to what it
    /// judged, so the preflight runs again rather than start on its answer.
    #[test]
    fn another_projects_new_worktree_makes_a_preflight_run_again() {
        let (mut app, i) = with_ops();
        let before = Basis::of(&app.snapshot(i).unwrap());
        assert_eq!(Basis::of(&app.snapshot(i).unwrap()), before);
        let ops3 = app.tickets.iter().position(|tv| tv.t.key == "OPS-3").unwrap();
        let pending = app.tickets[ops3].t.pending_worktree.as_mut().unwrap();
        pending.folder = Some("/srv/wt/OPS-3".into());
        assert_ne!(Basis::of(&app.snapshot(i).unwrap()), before);
    }

    /// An agent of a sandboxed project is refused before anything runs, saying what to do.
    #[test]
    fn an_agent_of_a_sandboxed_project_is_told_to_turn_sandbox_off() {
        let mut app = acme_app();
        app.projects[0].sandboxed = true;
        let i = app.tickets.iter().position(|tv| tv.t.agent.is_some()).unwrap();
        let why = app.snapshot(i).unwrap_err();
        let want = format!(
            "agents don't run sandboxed: turn Sandbox off in the project's settings ({} ,) to \
             start it",
            crate::keys::prefix()
        );
        assert_eq!(why, want);
        let j = app.tickets.iter().position(|tv| tv.t.key == "ENG-52").unwrap();
        assert!(app.snapshot(j).is_ok(), "a ticket's");
    }

    /// A path the hooks' command line can't hold refuses the start, taskman's own binary included.
    #[test]
    fn a_path_the_hooks_cant_be_told_refuses() {
        let app = acme_app();
        let t = &app.tickets.iter().find(|tv| tv.t.key == "ENG-52").unwrap().t;
        let policy = crate::sandbox::launch::tests::policy();
        assert_eq!(told(t, &policy, Path::new("/usr/bin/taskman")), None);
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/opt/task\xffman"));
        assert!(told(t, &policy, odd).unwrap().contains("isn't text"));
        let mut policy = policy;
        policy.folder = odd.to_path_buf();
        assert!(told(t, &policy, Path::new("/usr/bin/taskman")).is_some());
    }
}
