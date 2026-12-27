//! The sessions in the pane: starting them (one copy each, under the owner lock), their names,
//! and handing them to another terminal (`ctrl+a t`, `taskman resume`) and back.

use super::launch::Given;
use super::poll::remove_status_at;
use super::sync::Msg;
use super::{AgentState, App, Away, Gone, Id, Level, Mode};
use crate::background;
use crate::session::{self, End, Session};
use crate::store::{self, Ticket};
use crate::{keys, limits, resume, untrusted};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long `ctrl+a t` waits for the CLI to quit before stopping it.
pub(super) const HAND_OFF_WAIT: Duration = Duration::from_secs(5);
/// How often a session's refused clipboard requests of one kind are toasted at most.
pub(super) const CLIPBOARD_WARN_EVERY: Duration = Duration::from_secs(60);
/// What taskman's own variables a tmux window gets, so `taskman resume` there finds the same state,
/// config and CLIs: tmux gives new windows its server's environment, not taskman's.
const TMUX_ENV: [&str; 8] = [
    "XDG_STATE_HOME",
    "XDG_CONFIG_HOME",
    "TASKMAN_CONFIG",
    "TASKMAN_CLAUDE",
    "TASKMAN_CODEX",
    "TASKMAN_NO_AUTOUPDATE",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
];

impl App {
    /// Marks the session on screen (`in_view`: the selected one, or the one the needs-you view
    /// shows) as the one whose clipboard writes are kept, and the one marked before as not,
    /// dropping the write it had waiting. Only the session in view may set the clipboard, as in
    /// tmux and foot: a program in one the user isn't looking at could otherwise
    /// replace what they just copied, or put there what they'd paste into a shell. Called before
    /// writes are taken and again before they're forwarded, so whatever changed the selection
    /// meanwhile (a key, a click, the find box, a ticket closed) is caught either way.
    pub(super) fn sync_clipboard_owner(&mut self) {
        // In the needs-you view, a session its own prompt put on screen gets the clipboard only
        // once the user has chosen it.
        let chosen = !matches!(self.mode, super::Mode::Answer(_)) || self.answer_may_copy();
        let owner = (self.viewed().filter(|_| chosen))
            .and_then(|tv| tv.session.as_ref())
            .map(Session::selected);
        let unchanged = match (&owner, &self.clipboard_owner) {
            (Some(new), Some(old)) => new.is(old),
            (new, old) => new.is_none() && old.is_none(),
        };
        if unchanged {
            return;
        }
        if let Some(old) = self.clipboard_owner.take() {
            old.set(false);
            if let Some(s) = self.session_of(&old) {
                s.drop_clipboard();
            }
        }
        if let Some(new) = &owner {
            new.set(true);
        }
        self.clipboard_owner = owner;
    }

    /// The session whose `Selected` is `selected`, if it's still running.
    fn session_of(&self, selected: &session::Selected) -> Option<&Session> {
        self.tickets.iter().filter_map(|tv| tv.session.as_ref()).find(|s| s.selected().is(selected))
    }

    /// Queues the selected session's clipboard write for the terminal, and warns of a request
    /// the sessions refused (`session::Refused`): one a pass, the one that matters most, and once
    /// a minute at most for each session and why, so a program that keeps asking can't flood the
    /// toasts. A background session's write was refused as it came (`session::Selected`), and is
    /// dropped, not kept for when it's selected, which would be as unexpected.
    pub(super) fn take_clipboards(&mut self) {
        self.sync_clipboard_owner();
        let now = Instant::now();
        let mut warning: Option<(usize, session::Refused)> = None;
        for (i, tv) in self.tickets.iter().enumerate() {
            let Some(s) = &tv.session else { continue };
            let (write, refused) = s.take_clipboard();
            if let Some(write) = write {
                self.clipboard_out.push(session::Outgoing { write, from: Some(s.selected()) });
            }
            for why in refused {
                if warn_due(&tv.clipboard_warned, why, now)
                    && warning.is_none_or(|(_, w)| why.rank() < w.rank())
                {
                    warning = Some((i, why));
                }
            }
        }
        if let Some((i, why)) = warning {
            let shown = self.answer_shown() == Some(i);
            let tv = &mut self.tickets[i];
            tv.clipboard_warned.retain(|(w, _)| !w.same(why));
            tv.clipboard_warned.push((why, now));
            let name = tv.t.display();
            // Behind the needs-you view, selecting it takes leaving the view first.
            let msg = match why {
                session::Refused::Background if shown => {
                    format!("{name} tried to copy before you'd chosen it; copy again once you have")
                }
                session::Refused::Background if matches!(self.mode, super::Mode::Answer(_)) => {
                    let p = crate::keys::prefix();
                    format!(
                        "{name} tried to copy behind the needs-you view; {p} W leaves it, then \
                         select it and copy again"
                    )
                }
                _ => why.toast(name),
            };
            self.warn(msg);
        }
    }

    /// The clipboard write to send the terminal now: the last queued whose session is still the
    /// selected one (taskman's own copies always are). The others are dropped, and warned of
    /// with the next `take_clipboards`.
    pub fn clipboard_to_forward(&mut self) -> Option<session::ClipboardWrite> {
        self.sync_clipboard_owner();
        let mut last = None;
        for out in std::mem::take(&mut self.clipboard_out) {
            match out.from {
                Some(from) if !from.get() => {
                    if let Some(s) = self.session_of(&from) {
                        s.refuse_background();
                    }
                }
                _ => last = Some(out.write),
            }
        }
        last
    }

    pub(super) fn ensure_selected_session(&mut self) {
        let area = self.areas.claude;
        let Some(tv) = self.tickets.get(self.sel) else { return };
        // Selecting a sleeping session starts it again, on the same conversation: but for one
        // held at its CLI's usage limit, which `start_session` leaves until the user asks.
        // Zoomed out of it on the tiles, it waits until it's opened.
        if tv.dormant() && !tv.waiting() && area.width > 0 && !self.session_hidden() {
            self.start_session(self.sel);
        }
        // An agent can only message sessions that are running: once a project's agent that
        // messages runs, start its ticket sessions that can be messaged too, one per tick. A
        // ticket that's away won't start, nor one held at its CLI's usage limit, and finding it
        // every tick would hold up the rest. One asleep stays asleep: waking them all would undo
        // the memory they were put to sleep to save, or the limit they stopped for. The agent
        // sees it asleep (`taskman status`) and wakes the one it needs (`taskman wake`).
        if area.width > 0
            && let Some(i) = (0..self.tickets.len()).find(|&i| {
                let tv = &self.tickets[i];
                #[cfg(target_os = "linux")]
                if self.offering(&tv.t) {
                    return false;
                }
                tv.t.agent.is_none()
                    && self.messageable(&tv.t)
                    && tv.session.is_none()
                    && tv.status.state == AgentState::NotStarted
                    && !tv.asleep
                    && !tv.waiting()
                    && !tv.start_pending()
                    && tv.away.is_none()
                    && !self.held(tv)
                    && self.tickets.iter().any(|a| {
                        a.t.agent.is_some()
                            && self.messageable(&a.t)
                            && a.t.repo == tv.t.repo
                            && a.session.as_ref().is_some_and(|s| !s.exited())
                    })
            })
        {
            self.start_session(i);
        }
        // Not while its last CLI is still being reaped: `start_session` would refuse, and the
        // request would be lost. But for one held at its CLI's usage limit, which is refused
        // either way: at once, so a wake that waits for it is told now, not that it's starting.
        // Nor while gh is asked for its token: it would hold up the rest until gh answers.
        if area.width > 0
            && let Some(i) = self.tickets.iter().position(|tv| {
                #[cfg(target_os = "linux")]
                if self.offering(&tv.t) {
                    return false;
                }
                tv.start && !tv.start_pending() && (!tv.reaping() || self.held(tv))
            })
        {
            self.tickets[i].start = false;
            // Not started yet, or asleep (`taskman wake`). Otherwise it started some other way
            // meanwhile, and a wake's grace goes with the start it asked for.
            if self.tickets[i].dormant() {
                self.start_session(i);
            } else {
                self.tickets[i].woken = false;
                self.tickets[i].drop_answers();
            }
        }
    }

    fn start_session(&mut self, i: usize) {
        // Never in the main checkout in place of a worktree the user asked for, and never while
        // it's away: running elsewhere, or handed off until the user brings it back. Refused, a
        // wake's grace goes with the start (`woken`).
        if self.tickets[i].waiting() || self.tickets[i].away.is_some() {
            self.tickets[i].woken = false;
            self.tickets[i].drop_answers();
            return;
        }
        // Nor before the user has said yes to what a sandboxed session committed on its branch,
        // which would run unsandboxed (`Ticket::review`). Its pane says so, and Enter starts it.
        if self.tickets[i].t.review {
            let tv = &mut self.tickets[i];
            // Drawn ahead of the hold's reason, which the user must see to clear it: a start
            // that's refused here never reached the lock, nor looked for its folder.
            (tv.lock_error, tv.gone) = (None, None);
            tv.woken = false;
            tv.drop_answers();
            tv.status.state = AgentState::Exited;
            return;
        }
        // Nor, sandboxed, while its project's offer waits for an answer, which records what its
        // start goes by: the start queue tries again once it's answered.
        #[cfg(target_os = "linux")]
        if self.offering(&self.tickets[i].t) {
            self.tickets[i].start = true;
            return;
        }
        // Nor while its preflight runs: its reply starts it, or says why not.
        #[cfg(target_os = "linux")]
        if self.tickets[i].preflight.is_some() {
            return;
        }
        // Nor at its CLI's usage limit, unless the user asked for this one (`ask_for`): every
        // start comes through here, so this is the one gate. Its pane says why, and Enter there
        // asks.
        if self.held(&self.tickets[i]) {
            self.tickets[i].woken = false;
            self.tickets[i].drop_answers();
            return;
        }
        // Nor while its last CLI is still being reaped (a restart, say): the lock is taskman's,
        // not the CLI's, so it wouldn't keep a second copy off the same conversation. The next
        // tick tries again, within a moment.
        if self.tickets[i].reaping() {
            return;
        }
        // Nor before its project's own GitHub account's token is read for it, which goes in its
        // environment: gh's answer wakes the loop, and the start queue tries again (`start`). A
        // sandboxed session's gets none.
        let sandboxed = self.sandboxed(&self.tickets[i].t);
        // Nor before its CLI has said its version, which says what hooks it's given. Asked for
        // together.
        if !sandboxed && (self.gh_token_wait(i) | self.version_wait(i)) {
            self.tickets[i].start = true;
            return;
        }
        // Both answers are this start's: one refused below goes with it, and a later start asks
        // again. Err leaves the session as it would be without the account, and says why.
        let version = self.tickets[i].cli_version.take();
        let gh = self.tickets[i].gh_read.take().and_then(|r| r.got);
        let (token, without) = match gh {
            Some(Ok(token)) => (Some(token), None),
            Some(Err(e)) => (None, Some(super::launch::gh_token_notice(&self.tickets[i].t, &e))),
            None => (None, None),
        };
        // A wake's grace is for this start only, whether or not it then succeeds; one put off
        // above, by the reaping, keeps it for the try that follows.
        let woken = std::mem::take(&mut self.tickets[i].woken);
        // Starting wakes it, or it runs elsewhere now: either way it isn't asleep.
        self.tickets[i].rouse();
        // A restart keeps the pane's claim: taking it again would find it held, by taskman itself.
        let path = resume::owner_file(&self.tickets[i].t.repo, &self.tickets[i].t.key);
        let taken = match self.tickets[i].hold.take() {
            Some(hold) => Ok(Ok(hold)),
            None => resume::take(&path),
        };
        (self.tickets[i].lock_error, self.tickets[i].gone) = (None, None);
        let hold = match taken {
            Ok(Ok(hold)) => hold,
            Ok(Err(resume::Owner::Closing)) => {
                // Enter tries again (`restart_session`) once the removal is done.
                let msg = resume::closing(self.tickets[i].t.display());
                self.tickets[i].status.state = AgentState::Exited;
                self.warn(msg);
                return;
            }
            Ok(Err(_)) => {
                self.tickets[i].away = Some(Away::Outside);
                return;
            }
            // The lock is what keeps a session to one copy: without it, `taskman resume` could
            // start a second on the same conversation. So a lock that can't be taken (a state
            // folder that can't be written, say) stops the session starting; the pane says why,
            // and Enter tries again (`restart_session`).
            Err(e) => {
                let in_view = self.in_view() == Some(i);
                let tv = &mut self.tickets[i];
                tv.status.state = AgentState::Exited;
                tv.status.seen = in_view;
                tv.lock_error = Some(format!("{}: {e}", store::tilde(&path)));
                let msg = format!(
                    "Couldn't take {}'s session lock: {e}; fix it, then press Enter to retry",
                    tv.t.display()
                );
                self.error(msg);
                return;
            }
        };
        // Never in a folder that's gone, a worktree removed by hand or a project moved: the CLI
        // would start in the home folder and take it for the ticket's checkout. Checked under the
        // claim, so a session running in another terminal shows as that; let go of unchanged. The
        // pane says why, and Enter makes the worktree again (`remake_worktree`) or tries again.
        self.tickets[i].gone = Gone::of(&self.tickets[i].t);
        if let Some(gone) = self.tickets[i].gone {
            drop(hold);
            let in_view = self.in_view() == Some(i);
            let tv = &mut self.tickets[i];
            tv.status.state = AgentState::Exited;
            tv.status.seen = in_view;
            let msg = self.gone_toast(i, gone);
            self.error(msg);
            return;
        }
        // Nor an ordinary session in a sandboxed ticket's clone, whatever led its folder there (a
        // worktree registration gone stale, a link changed): it would run the clone's git hooks and
        // settings, which its session wrote, on the host, outside any sandbox. Under the claim, as
        // `taskman resume` checks.
        if !sandboxed {
            let refused = match crate::clone::owner_of(&self.tickets[i].t.cwd, &self.guards()) {
                Ok(None) => None,
                Ok(Some(r)) => Some(format!(
                    "{}'s session doesn't start: {}",
                    untrusted::line(self.tickets[i].t.display()),
                    crate::clone::a_clones(&self.tickets[i].t.cwd, r)
                )),
                Err(e) => Some(format!(
                    "{}'s session doesn't start: {e}",
                    untrusted::line(self.tickets[i].t.display())
                )),
            };
            if let Some(why) = refused {
                drop(hold);
                let tv = &mut self.tickets[i];
                tv.end = Some(End::StartFailed(why.clone()));
                tv.status.state = AgentState::Exited;
                self.error(why);
                return;
            }
        }
        let hold = hold.taskman();
        // An agent chosen sandboxed (its project's default, from before agents could choose)
        // doesn't start: agents work in the main checkout, never sandboxed yet.
        if sandboxed && self.tickets[i].t.agent.is_some() {
            drop(hold);
            let why = format!(
                "{} is sandboxed, and {}; {} S restarts it normally",
                untrusted::line(self.tickets[i].t.display()),
                super::tickets::AGENT_NOT_SANDBOXED,
                crate::keys::prefix()
            );
            let tv = &mut self.tickets[i];
            tv.end = Some(End::StartFailed(why.clone()));
            tv.status.state = AgentState::Exited;
            self.error(why);
            return;
        }
        // A sandboxed ticket's starts once its preflight passes, never in its clone, nor its
        // project's checkout, without the sandbox: it runs on a worker, with the claim held, and
        // its reply starts it (`preflown`).
        if sandboxed {
            #[cfg(target_os = "linux")]
            self.start_preflight(i, hold, woken);
            #[cfg(not(target_os = "linux"))]
            {
                drop(hold);
                let tv = &mut self.tickets[i];
                tv.end = Some(End::StartFailed(
                    "Sandboxed sessions are Linux only for now: run the session normally".into(),
                ));
                tv.status.state = AgentState::Exited;
            }
            return;
        }
        self.tickets[i].cli_version = version;
        self.spawn_session(i, hold, woken, Given::Token(token.as_ref()), without);
        self.tickets[i].cli_version = None;
    }

    /// Starts ticket `i`'s session in its pane, its claim `hold` taken: what `start_session` does
    /// once nothing stops it, `woken` and with what it gives the session (`Given`) as it found
    /// them, `without` saying why it has no token where it should.
    pub(super) fn spawn_session(
        &mut self,
        i: usize,
        hold: resume::Hold,
        woken: bool,
        given: super::launch::Given,
        without: Option<String>,
    ) {
        self.fork_source_gone(i);
        let area = self.areas.claude;
        let name = self.qualified(&self.tickets[i].t);
        let launch = super::launch::launch_id();
        let sandboxed = matches!(given, super::launch::Given::Sandbox(_));
        let (cmd, watch, resumed) =
            match self.starting(i, &name, &launch, Instant::now(), woken, given) {
                Ok(started) => started,
                // Only a sandboxed start fails here: its settings couldn't be built whole.
                Err(why) => {
                    #[cfg(target_os = "linux")]
                    self.refuse_start(i, &why);
                    #[cfg(not(target_os = "linux"))]
                    let _ = why;
                    return;
                }
            };
        // portable-pty starts a command in the home folder when its own isn't a folder, which a
        // sandboxed session's policy never judged: its clone, checked a moment ago, must still be.
        if sandboxed && !cmd.get_cwd().is_some_and(|c| Path::new(c).is_dir()) {
            #[cfg(target_os = "linux")]
            self.refuse_start(i, "its clone's folder is gone; press Enter to try again");
            return;
        }
        let opening = self.opening(&self.tickets[i].t, resumed.is_some());
        let cli = self.tickets[i].t.cli;
        // What the status file says is an earlier start's: at taskman's next start it would pass
        // for the session's latest conversation (`take_leftover_status`).
        let status = store::status_file(&self.tickets[i].t.repo, &self.tickets[i].t.key);
        remove_status_at(&status);
        let deaf = cli.cant_be_told(self.version_of(&self.tickets[i].t), &status);
        // So is a turn it left unfinished: this start's first turn begins afresh. Its log stays.
        let _ = std::fs::remove_file(crate::events_log::pending_path(&status));
        let wake = self.wake.clone();
        let (scrollback, colours) = (self.config.scrollback, self.theme.colours);
        #[cfg(test)]
        self.spawned.push(cmd.clone());
        match Session::spawn(cmd.clone(), &name, area.height, area.width, scrollback, wake, colours)
        {
            Ok(s) => {
                let tv = &mut self.tickets[i];
                tv.session = Some(s);
                tv.end = None;
                tv.last_screen = None;
                tv.hold = Some(hold);
                tv.name = Some(name);
                tv.launch = Some(launch);
                tv.opening = opening;
                tv.deaf = deaf;
                tv.watch = watch;
                tv.status.started(opening == super::messages::Opening::Resumed);
                if let Some(transcript) = resumed {
                    self.read_limits(i, transcript);
                }
                if let Some(msg) = without {
                    self.warn(msg);
                }
            }
            // The pane says why; the toast only points there from another ticket.
            Err(e) => {
                let in_view = self.in_view() == Some(i);
                let tv = &mut self.tickets[i];
                let (install, var) = (tv.t.cli.product(), tv.t.cli.program_var());
                tv.end = Some(End::StartFailed(session::start_error(&cmd, &e, install, var)));
                tv.status.state = AgentState::Exited;
                tv.status.seen = in_view;
                if !in_view {
                    let msg =
                        format!("{}'s {} session didn't start", tv.t.display(), tv.t.cli.label());
                    self.error(msg);
                }
            }
        }
    }

    /// Reads, on a thread, the account's usage limits that `transcript`, the conversation ticket
    /// `i`'s session has just resumed, last held, for a CLI that writes them there
    /// (`limits::last_in`): Codex runs no hook until the session's first turn, so its number
    /// would wait for the user's first prompt. The App merges it and saves it as a hook would
    /// (`limits_read`).
    pub(super) fn read_limits(&self, i: usize, transcript: PathBuf) {
        let t = &self.tickets[i].t;
        let Some(folder) = t.cli.limits_folder() else { return };
        let (cli, id, tx) = (t.cli, (t.repo.clone(), t.key.clone()), self.tx.clone());
        std::thread::spawn(move || {
            if let Some(reading) = limits::last_in(cli, &folder, &transcript) {
                let _ = tx.send(Msg::Limits(id, reading));
            }
        });
    }

    /// A reading `read_limits` found: merged into the footer's facts, as the account's, and saved
    /// beside the status file of its ticket while that's still listed, so a ticket closed
    /// meanwhile gets no file back.
    pub(super) fn limits_read(&mut self, id: &Id, reading: limits::Reading) {
        self.limits.fold(&reading, crate::util::now());
        if let Some(tv) = self.tickets.iter().find(|tv| tv.t.is(&id.0, &id.1)) {
            let _ = limits::save(&store::status_file(&tv.t.repo, &tv.t.key), reading);
        }
    }

    /// What other sessions message ticket `i`'s session by: the name it started with while it
    /// runs, else the one it would start with now.
    pub fn session_name(&self, i: usize) -> String {
        let tv = &self.tickets[i];
        match &tv.name {
            Some(name) if tv.session.is_some() => name.clone(),
            _ => self.qualified(&tv.t),
        }
    }

    /// The ticket's key, as `project/KEY` while another project has the same key: the name its
    /// session starts with, and how toasts and replies name it. Never one another running session
    /// has (`store::session_name`).
    pub(super) fn qualified(&self, t: &Ticket) -> String {
        let running: Vec<&str> = self
            .tickets
            .iter()
            .filter(|tv| tv.session.is_some() && !tv.t.is(&t.repo, &t.key))
            .filter_map(|tv| tv.name.as_deref())
            .collect();
        store::session_name(t, &self.projects, self.tickets.iter().map(|tv| &tv.t), &running)
    }

    /// `ctrl+a R`, and Enter on a session that's down: stops ticket `i`'s session; the next
    /// tick starts it again, once its CLI is gone. The user's own ask for it, which at its CLI's
    /// usage limit is what lets it start.
    pub(super) fn restart_session(&mut self, i: usize) {
        self.ask_for(i);
        if let Some(tv) = self.tickets.get_mut(i) {
            tv.stop_session();
            tv.status.state = AgentState::NotStarted;
            // The user's yes, once a frame has shown them what it holds for (`review_shown`).
            if tv.review_shown.take() && tv.t.held() {
                self.looked(i);
            }
        }
    }

    /// `restart_session`, saying so.
    pub(super) fn restart_with_toast(&mut self, i: usize) {
        let Some(tv) = self.tickets.get(i) else { return };
        let cli = tv.t.cli.label();
        self.restart_session(i);
        self.toast(format!("Restarting {cli} session…"));
    }

    /// What `start_session` says when ticket `i`'s folder is `gone`: what's missing, and what to
    /// do about it.
    fn gone_toast(&self, i: usize, gone: Gone) -> String {
        let t = &self.tickets[i].t;
        let what = gone.what(t, &self.project_name(t));
        match gone {
            Gone::Worktree => {
                let on = t.branch.as_deref().map(|b| format!(" on {}", untrusted::line(b)));
                format!(
                    "{what}: Enter makes its worktree again{}, {} x closes the ticket",
                    on.unwrap_or_default(),
                    keys::prefix()
                )
            }
            Gone::Project => format!(
                "{what}, so {}'s session didn't start: put the folder back and press Enter, or \
                 delete the project in Settings and add it where it is now",
                untrusted::line(t.display())
            ),
        }
    }

    /// The name of `t`'s project, for messages.
    pub(crate) fn project_name(&self, t: &Ticket) -> String {
        self.project_of(t)
            .map_or_else(|| store::project_name(&t.repo), |p| self.projects[p].name.clone())
    }

    /// Enter on ticket `i`, whose session didn't start because its folder is gone: a worktree
    /// removed outside taskman is made again where it was, on its branch, and the session starts
    /// in it once git is done. Anything else (the folder is back, or it was the project's) tries
    /// again.
    pub(super) fn remake_worktree(&mut self, i: usize) {
        // The user's own ask for its session, at its CLI's usage limit too.
        self.ask_for(i);
        let Some(tv) = self.tickets.get_mut(i) else { return };
        tv.stop_session();
        tv.gone = None;
        tv.status.state = AgentState::NotStarted;
        let t = &self.tickets[i].t;
        let Some(p) = self.project_of(t).filter(|_| Gone::of(t) == Some(Gone::Worktree)) else {
            return;
        };
        let t = &mut self.tickets[i].t;
        // A cwd that's empty or relative was never a worktree taskman made: the project's
        // settings say where one goes.
        let folder = Some(t.cwd.clone()).filter(|f| f.is_absolute());
        t.pending_worktree = Some(store::PendingWorktree {
            base: t.base.clone(),
            folder,
            branch: t.branch.clone(),
            adopt: t.branch_is_ours(),
            ..Default::default()
        });
        self.create_worktree(p, i);
    }

    /// Enter on a session that ended because Claude runs its conversation in the background:
    /// stops that copy, off the UI thread. `background_stopped` resumes it here.
    pub(super) fn stop_background_copy(&mut self) {
        // A sandboxed session's screen names no job of the host's (see the poll).
        if self.tickets.get(self.sel).is_some_and(|tv| tv.t.clone_id.is_some()) {
            return;
        }
        // The user's own ask for its session, at its CLI's usage limit too.
        self.ask_for(self.sel);
        let Some(tv) = self.tickets.get_mut(self.sel) else { return };
        let (Some(b), Some(launch)) = (&mut tv.background, tv.launch.clone()) else { return };
        if b.stopping {
            return;
        }
        b.stopping = true;
        b.error = None;
        let id: Id = (tv.t.repo.clone(), tv.t.key.clone());
        let (job, stop) = (b.id.clone(), self.stop_background.clone());
        let failed = (id.clone(), launch.clone());
        self.reporter().spawn(
            "stopping the background copy".into(),
            move || Msg::BackgroundStopped(id, launch, stop(&job)),
            move |e| Msg::BackgroundStopped(failed.0, failed.1, Err(e)),
        );
    }

    /// `claude stop` finished. A session that started again meanwhile isn't the one it was for.
    pub(super) fn background_stopped(&mut self, id: &Id, launch: &str, res: Result<(), String>) {
        let Some(i) = self.tickets.iter().position(|tv| tv.t.is(&id.0, &id.1)) else { return };
        let tv = &mut self.tickets[i];
        if tv.launch.as_deref() != Some(launch) {
            return;
        }
        let Some(b) = &mut tv.background else { return };
        b.stopping = false;
        match res {
            // Resumes as Enter does on any ended session: the next tick starts it.
            Ok(()) => {
                tv.stop_session();
                tv.status.state = AgentState::NotStarted;
            }
            Err(e) => {
                b.error = Some(format!(
                    "{e}. Run `{}` yourself, then press Enter.",
                    background::by_hand(&b.id)
                ));
            }
        }
    }

    /// Enter on a session that's handed off or back: resumes it in the pane, with whatever it did
    /// outside. Started now, as the next poll would mark it back again but for a start that waits
    /// for an answer (`start`).
    pub(super) fn bring_back(&mut self) {
        // The user's own ask for it, at its CLI's usage limit too.
        self.ask_for(self.sel);
        let Some(tv) = self.tickets.get_mut(self.sel) else { return };
        tv.away = None;
        tv.stop_session();
        tv.status.state = AgentState::NotStarted;
        self.start_session(self.sel);
    }

    /// `ctrl+a t`: stops ticket `i`'s session in the pane, so it can continue in another terminal
    /// with `taskman resume`. The CLI is asked to quit and given time to; see `handed_off`.
    pub(super) fn hand_off(&mut self, i: usize) {
        let Some(tv) = self.tickets.get(i) else { return };
        let name = tv.t.display().to_string();
        // `taskman resume` refuses it, so it would have nowhere to go: not offered either, for one
        // handed off before Sandbox went on.
        if self.sandboxed(&tv.t) && !matches!(tv.away, Some(Away::Leaving(_) | Away::Outside)) {
            return self.warn(format!(
                "{name} is sandboxed, and a sandboxed session can't be handed off yet"
            ));
        }
        let Some(tv) = self.tickets.get_mut(i) else { return };
        match tv.away {
            Some(Away::Leaving(_)) => return,
            Some(Away::Outside) => {
                return self.warn(format!("{name} is already running in another terminal"));
            }
            Some(Away::HandedOff | Away::Back) => return self.offer_resume(i),
            None => {}
        }
        let unstarted = format!("{name}'s session hasn't started: there's nothing to hand off yet");
        if tv.waiting() {
            return self.warn(unstarted);
        }
        match &tv.session {
            Some(s) if !s.exited() => {
                s.hang_up();
                tv.away = Some(Away::Leaving(Instant::now()));
            }
            _ if tv.t.session_id.as_deref().is_some_and(|sid| tv.t.cli.has_conversation(sid)) => {
                self.handed_off(i);
            }
            _ => self.warn(unstarted),
        }
    }

    /// The CLI quit after `ctrl+a t`, or took too long and is stopped: the pane won't start it
    /// again until the user brings it back, and the command that continues it is offered. The
    /// claim says it's handed off and goes once the CLI is gone (`release_handed_off`), so
    /// `taskman resume` takes over only then.
    pub(super) fn handed_off(&mut self, i: usize) {
        let tv = &mut self.tickets[i];
        tv.stop_session();
        let path = resume::owner_file(&tv.t.repo, &tv.t.key);
        tv.hold = tv.take_hold();
        if tv.hold.is_none() {
            tv.hold = resume::take(&path).ok().and_then(Result::ok);
        }
        if let Some(hold) = &mut tv.hold {
            hold.write(resume::HANDED_OFF);
        }
        tv.away = Some(Away::HandedOff);
        tv.status.state = AgentState::NotStarted;
        tv.release_handed_off();
        self.offer_resume(i);
    }

    /// Copies the command that continues ticket `i`'s session elsewhere and, inside tmux, offers a
    /// window running it.
    fn offer_resume(&mut self, i: usize) {
        let line = self.resume_line(i);
        self.copy_as(line.clone(), Some(format!("`{line}`: run it in another terminal")));
        let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
        if in_tmux && matches!(self.mode, Mode::Normal) {
            let t = &self.tickets[i].t;
            self.mode = Mode::OfferTmux((t.repo.clone(), t.key.clone()));
        }
    }

    /// `taskman resume KEY` for ticket `i`, with `--project` when the key needs it.
    pub fn resume_line(&self, i: usize) -> String {
        let t = &self.tickets[i].t;
        let project =
            self.project_of(t).map(|p| self.projects[p].name.as_str()).unwrap_or_default();
        resume::command_line(t, project, self.tickets.iter().map(|tv| &tv.t))
    }

    /// Runs `taskman resume` for ticket `id` in a new tmux window, in the session's folder.
    pub(super) fn open_in_tmux(&mut self, id: &Id) {
        let Some(i) = self.tickets.iter().position(|tv| tv.t.is(&id.0, &id.1)) else { return };
        let mut line = self.resume_line(i);
        // The link to the running binary: the window's PATH may have no taskman, or another one.
        if let Some(bin) = &self.bin_dir {
            line = line.replacen(
                "taskman",
                &resume::quote(&bin.join("taskman").display().to_string()),
                1,
            );
        }
        let t = &self.tickets[i].t;
        let mut cmd = std::process::Command::new("tmux");
        cmd.args(["new-window", "-n"]).arg(t.display()).arg("-c").arg(&t.cwd);
        for var in TMUX_ENV {
            if let Some(v) = std::env::var_os(var) {
                let mut pair = OsString::from(format!("{var}="));
                pair.push(v);
                cmd.arg("-e").arg(pair);
            }
        }
        cmd.arg(line);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let why = match crate::proc::run(&mut cmd, Duration::from_secs(5)) {
                Ok(out) if out.status.success() => return,
                Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
                Err(e) => e.to_string(),
            };
            let _ = tx.send(Msg::Toast(Level::Warn, format!("Couldn't open a tmux window: {why}")));
        });
    }
}

/// Whether to warn that a session's clipboard request was refused for `why`, at `now`: not when
/// `warned` (when it was last warned of each) has the same reason within `CLIPBOARD_WARN_EVERY`.
pub(super) fn warn_due(
    warned: &[(session::Refused, Instant)],
    why: session::Refused,
    now: Instant,
) -> bool {
    warned.iter().all(|(w, at)| !w.same(why) || now.duration_since(*at) >= CLIPBOARD_WARN_EVERY)
}
