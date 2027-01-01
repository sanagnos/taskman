//! One ticket or agent as the TUI holds it (`TicketView`): its session, its state, its fetched
//! tracker and PR panels, and which of their comments are new.

use super::sleep::Watch;
use super::sync::STALE;
use super::{AgentState, Gone, Remote, Status};
use crate::github::{self, Pr, PrState};
use crate::session::{End, Parser, Reaper, Session};
use crate::status_file::Record;
use crate::store::{self, Ticket};
use crate::tracker::{Access, Issue};
use crate::worktree;
use crate::{keys, resume, untrusted, util};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

/// A session that runs, or ran, in another terminal instead of the pane (`ctrl+a t`, `taskman
/// resume`). It's never started in the pane by itself while it's away: Enter brings it back.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Away {
    /// `ctrl+a t` asked the CLI to quit; it's handed off once it has.
    Leaving(Instant),
    /// Handed off, and `taskman resume` hasn't picked it up.
    HandedOff,
    /// Running in another terminal; its hooks still report its state.
    Outside,
    /// It ran in another terminal and ended there.
    Back,
}

/// What a sandboxed session's last import came to, when there's something to say of it
/// (`TicketView::fetch_note`).
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(dead_code, reason = "only sandboxed sessions note it, on Linux; tested everywhere")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetch {
    /// Nothing came across.
    NotFetched,
    /// Its commits came, and its branch didn't follow them.
    Kept,
    /// Its branch came and followed, off commits it had before its session was sandboxed.
    Dropped,
    /// Its branch came and followed, but the session's clone wasn't on it: what it committed
    /// there didn't come.
    OffBranch,
}

pub struct TicketView {
    pub t: Ticket,
    pub session: Option<Session>,
    /// Its last session's CLI, still being hung up and reaped (`stop_session`). Until it's gone,
    /// no session starts in its place, its claim isn't let go and its folder isn't removed: see
    /// "Stopping a session" in docs/design.md.
    pub(super) reaper: Option<Reaper>,
    pub status: Status,
    pub jira: Remote<Issue>,
    pub pr: Remote<Option<Pr>>,
    /// Whether that PR is the ticket's own (`Lookup::own`).
    pub(super) own_pr: bool,
    /// When no PR is shown: the newest one closed without merging, for a note.
    pub closed_pr: Option<u64>,
    pub jira_scroll: u16,
    /// The newest message in its log, for the board (`App::poll_board`), and when that log last
    /// changed as last read.
    pub latest_message: Option<crate::events_log::Message>,
    pub(super) log_stamp: Option<std::time::SystemTime>,
    pub gh_scroll: u16,
    /// Modification times of the hook's "Claude touched Jira / GitHub" signal files.
    pub(super) jira_signal: Option<SystemTime>,
    pub(super) gh_signal: Option<SystemTime>,
    /// When its session's reading of the account's usage limits was last written, as last read
    /// (`limits::file`).
    pub(super) limits_stamp: Option<SystemTime>,
    /// A sandboxed session's note that its branch wasn't brought in at its last import, or
    /// didn't follow, or that the session was off it, or that an import was cut short
    /// (`App::read_imports`): which, and why, as shown.
    pub fetch_note: Option<(Fetch, String)>,
    /// The known entries of Claude Code's folder that weren't there at its sandboxed session's
    /// start (`sandbox::Policy::absent`): while that session runs, they rest on Claude Code's
    /// rules alone for it, and its project's Sandbox row says so (`App::config_absent`).
    pub config_absent: Vec<String>,
    /// When its session's record of what its conversations cost was last written, as last read
    /// (`spend::file`).
    pub(super) spend_stamp: Option<SystemTime>,
    /// A sandboxed session's costs as its outbox gave them, in a ledger of its own
    /// (`app::poll`), as a session's status line keeps its own file.
    pub(super) outbox_spend: crate::spend::Ledger,
    /// A Local files ticket's file and its modification time when last read; the panel rereads
    /// it when either changes.
    pub local_file: Option<(PathBuf, Option<SystemTime>)>,
    /// Its worktree is being created; the session starts once it's there.
    pub creating: bool,
    /// `prefix S` is moving it out of its worktree (`App::leave_worktree`): no session starts,
    /// and it can't close, until that's done.
    pub switching: bool,
    /// Its pane has drawn why it waits (`Ticket::held`), set by the drawing itself: `y` then
    /// clears the hold (`App::looked`), as the user has seen it, and not before, whether the start
    /// was refused in the background or a key came ahead of the frame.
    pub review_shown: std::cell::Cell<bool>,
    /// The thread creating it.
    pub(super) creation: Option<std::thread::JoinHandle<()>>,
    /// The creation's id, which its result carries (`Msg::Worktree`): a result for an earlier
    /// creation, from before the ticket closed and was added again, isn't this one's.
    pub(super) creation_id: u64,
    /// Its sandboxed session's preflight under way, which holds its claim until it answers.
    #[cfg(target_os = "linux")]
    pub(super) preflight: Option<super::preflight::Pending>,
    /// Added by `taskman add` and not selected since; the sidebar marks it.
    pub new: bool,
    /// Its session starts without being selected, once its last CLI is gone: an agent `taskman
    /// add` just added, or a ticket `taskman wake` asked for, so the agent that asked can message
    /// it.
    pub(super) start: bool,
    /// `taskman wake` asked for its next start, which gets the keep-awake grace even when it
    /// resumes its conversation (`App::starting`): it waits for the agent's message.
    pub(super) woken: bool,
    /// The name its session started with (`--name`), which can be the plain key while another
    /// project's ticket has the same key (see `store::session_name`).
    pub(super) name: Option<String>,
    /// The claim on its session while the pane runs it, so `taskman resume` can't start a second
    /// copy.
    pub(super) hold: Option<resume::Hold>,
    /// Which start of its session the pane runs (`launch::launch_id`), which its hooks' records
    /// name; see `takes`.
    pub(super) launch: Option<String>,
    /// How the session the pane runs began (`messages`).
    pub(super) opening: super::messages::Opening,
    /// Why the session its pane runs can't be told of a message, if it can't (`Cli::cant_be_told`).
    pub(super) deaf: Option<String>,
    /// A sandboxed session's Stop counter as the poll last read it from its outbox (`outbox`):
    /// any change is a turn's end.
    pub(super) outbox_stop: Option<u64>,
    /// What the file beside its status file says it shows, and over which record, by the record's
    /// time (`note_shown`).
    shown: Option<(&'static str, Option<std::time::SystemTime>)>,
    /// Why its session didn't start the last time it was tried: the owner lock couldn't be taken
    /// (`start_session`), as "<file>: <error>". Enter tries again.
    pub lock_error: Option<String>,
    /// Its session didn't start the last time it was tried because its folder is gone
    /// (`start_session`). Enter makes a ticket's worktree again (`remake_worktree`), or tries
    /// again.
    pub gone: Option<Gone>,
    pub away: Option<Away>,
    /// Its resume was refused because Claude runs the conversation in the background; Enter
    /// stops that copy and resumes here.
    pub background: Option<Blocked>,
    /// The ended session's screen was looked at for `background`.
    pub(super) screen_read: bool,
    /// Why its last session ended, or didn't start, for the pane; None once another is started or
    /// it's stopped.
    pub end: Option<End>,
    /// The ended session's last screen, once the session itself is let go (`release_ended`).
    pub(super) last_screen: Option<Arc<Mutex<Parser>>>,
    /// Another session's conversation id its hooks reported and it wasn't given, once told.
    pub(super) switched: Option<String>,
    /// Stopped to save memory, or at its CLI's usage limit (`sleep`), its state as it was;
    /// selecting it starts it again, unless the limit holds it. Not saved: after a restart
    /// nothing runs until selected anyway.
    pub asleep: bool,
    /// The user asked for its session while its CLI was at the usage limit they set
    /// (`App::ask_for`): it starts, and stays up past its turn's end, until usage is back under
    /// the limit, when this is cleared (`App::limit_tick`). A start at the limit needs it and a
    /// stop needs it unset, so taskman never alternates the two by itself.
    pub(super) asked: bool,
    /// What `sleep` looks at: when it was last selected and what runs under its CLI.
    pub(super) watch: Watch,
    /// Comment ids (and `c:`/`r:` PR ids, as in `seen_gh`) that were new when the ticket was
    /// selected or arrived while it was, read by then: the panels keep marking them `●` until
    /// the ticket is left (`leave`). Not saved.
    fresh_jira: Vec<String>,
    fresh_gh: Vec<String>,
    /// When its session's refused clipboard requests were last toasted, by why (`take_clipboards`).
    pub(super) clipboard_warned: Vec<(crate::session::Refused, Instant)>,
    /// What `taskman events` was last told of it (`App::note_events`).
    pub(super) feed: super::feed::Feed,
    /// Its project's own GitHub account's token, read for the start under way (`GhRead`).
    pub(super) gh_read: Option<super::launch::GhRead>,
    /// Its CLI's version, asked for the start under way.
    pub(super) cli_version: Option<super::launch::CliVersion>,
}

/// A session that ended because its conversation runs as a Claude background session.
pub struct Blocked {
    /// The job's id, as `background::job_id` took it from the screen.
    pub id: String,
    /// What Claude said, for the pane (untrusted: print it as it is, cleaned).
    pub message: String,
    /// `claude stop` is running.
    pub stopping: bool,
    /// Why it failed the last time.
    pub error: Option<String>,
}

/// What adding a ticket or agent found: it was already open, or is new; its index either way.
pub(super) enum Added {
    Open(usize),
    New(usize),
}

impl TicketView {
    /// Its claim, taken: the pane's, or that of a preflight under way, whose reply is then
    /// dropped as no run's.
    pub(super) fn take_hold(&mut self) -> Option<resume::Hold> {
        #[cfg(target_os = "linux")]
        if self.hold.is_none()
            && let Some(pending) = self.preflight.take()
        {
            return Some(pending.into_hold());
        }
        self.hold.take()
    }

    /// Whether its sandboxed session's preflight is under way, holding its claim.
    pub(super) fn preflighting(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.preflight.is_some() {
            return true;
        }
        false
    }

    pub(super) fn new(t: Ticket) -> Self {
        Self {
            t,
            session: None,
            reaper: None,
            status: Status::new(),
            jira: Remote::new(),
            pr: Remote::new(),
            own_pr: false,
            closed_pr: None,
            jira_scroll: 0,
            latest_message: None,
            log_stamp: None,
            gh_scroll: 0,
            jira_signal: None,
            gh_signal: None,
            limits_stamp: None,
            fetch_note: None,
            config_absent: Vec::new(),
            spend_stamp: None,
            outbox_spend: Default::default(),
            local_file: None,
            creating: false,
            switching: false,
            review_shown: Default::default(),
            creation: None,
            creation_id: 0,
            #[cfg(target_os = "linux")]
            preflight: None,
            new: false,
            start: false,
            woken: false,
            name: None,
            hold: None,
            launch: None,
            opening: Default::default(),
            deaf: None,
            outbox_stop: None,
            shown: None,
            lock_error: None,
            gone: None,
            away: None,
            background: None,
            screen_read: false,
            end: None,
            last_screen: None,
            switched: None,
            asleep: false,
            asked: false,
            watch: Watch::new(Instant::now(), false),
            fresh_jira: Vec::new(),
            fresh_gh: Vec::new(),
            clipboard_warned: Vec::new(),
            feed: Default::default(),
            gh_read: None,
            cli_version: None,
        }
    }

    /// Its session waits for a worktree: being created, or failed until the user retries or
    /// chooses the main checkout.
    pub fn waiting(&self) -> bool {
        self.creating || self.switching || self.t.pending_worktree.is_some()
    }

    /// Stops its session, if it has one: the CLI is hung up and reaped on a thread
    /// (`Session::stop`), kept as `reaper` while it runs. A session only starts once the last
    /// one's CLI is gone (`start_session`), so there's at most one to keep.
    pub(super) fn stop_session(&mut self) {
        self.rouse();
        self.background = None;
        self.screen_read = false;
        self.end = None;
        self.last_screen = None;
        if let Some(reaper) = self.session.take().and_then(Session::stop) {
            self.reaper = Some(reaper);
        }
    }

    /// Lets go of its ended session but for its last screen, which the pane goes on showing with
    /// why it ended: the history is most of a session's memory, tens of MB in a long one.
    pub(super) fn release_ended(&mut self) {
        let Some(s) = self.session.take() else { return };
        self.last_screen = Some(Arc::new(Mutex::new(s.last_screen())));
        if let Some(reaper) = s.stop() {
            self.reaper = Some(reaper);
        }
    }

    /// What the pane shows of the session: its screen while it runs, once it has ended (the
    /// last one, once it's let go) and while it's asleep (the last one). None when a message
    /// stands in for it.
    pub fn screen(&self) -> Option<&Arc<Mutex<Parser>>> {
        if self.background.is_some() {
            return None;
        }
        match &self.session {
            Some(s) => Some(&s.parser),
            None => self.last_screen.as_ref(),
        }
    }

    /// Its session has ended (`end` says why, once the poll has seen it), and the pane shows its
    /// last screen. Not one that's asleep, whose last screen shows too.
    pub fn ended(&self) -> bool {
        match &self.session {
            Some(s) => s.exited(),
            None => self.last_screen.is_some() && !self.asleep,
        }
    }

    /// Puts its session to sleep: stopped as a restart stops it, but its state stays as it was
    /// and `taskman status` says it's asleep, until it starts again. The marker is written first,
    /// so an agent never reads the state the stopped CLI's SessionEnd hook leaves. Its last
    /// screen stays, as an ended session's does (`release_ended`): one stopped in front of the
    /// user, as its CLI's usage limit stops it, leaves what it last said to be read.
    pub(super) fn sleep(&mut self) {
        let marker = asleep_marker(&self.t);
        if let Some(dir) = marker.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&marker, b"");
        let screen = self.session.as_ref().map(|s| Arc::new(Mutex::new(s.last_screen())));
        self.stop_session();
        self.last_screen = screen;
        self.asleep = true;
    }

    /// Notes what it shows for `taskman status` (`status_file::shown`) while its hooks' record at
    /// `path` can say otherwise: it waits on a permission prompt that a key answered or that Codex
    /// hasn't asked the user, or it works, with Codex's question still open. Removed once the two
    /// agree, and written again for each record, as one older than the record says nothing of it.
    pub(super) fn note_shown(&mut self, path: &std::path::Path) {
        let shown = match self.status.state {
            AgentState::Working if self.status.permission => Some("working"),
            AgentState::Done if self.status.permission => Some("done"),
            AgentState::Needs if self.status.held() => Some("needs"),
            _ => None,
        };
        let shown = shown.map(|word| (word, self.status.mtime));
        if shown == self.shown {
            return;
        }
        let file = crate::status_file::shown(path);
        let _ = match shown {
            Some((word, _)) => crate::status_file::write_whole(&file, word),
            None => std::fs::remove_file(file),
        };
        self.shown = shown;
    }

    /// No longer asleep: it started again, was handed off or stopped some other way. The screen
    /// it went to sleep on goes with that.
    pub(super) fn rouse(&mut self) {
        if std::mem::take(&mut self.asleep) {
            let _ = std::fs::remove_file(asleep_marker(&self.t));
            self.last_screen = None;
        }
    }

    /// Whether its session is down and the user hasn't asked for that: not started yet or asleep.
    pub(super) fn dormant(&self) -> bool {
        self.session.is_none() && (self.status.state == AgentState::NotStarted || self.asleep)
    }

    /// Whether its start waits for gh to answer for its project's own account's token.
    pub fn gh_pending(&self) -> bool {
        self.gh_read.as_ref().is_some_and(|r| r.pending())
    }

    /// Whether its start waits for an answer: gh's, or its CLI's of its version.
    pub(crate) fn start_pending(&self) -> bool {
        self.gh_pending() || self.cli_version.as_ref().is_some_and(|v| v.pending())
    }

    /// Lets go of gh's answer and the CLI's version for a start that went another way (refused,
    /// or started already): the next start asks again.
    pub(super) fn drop_answers(&mut self) {
        if !self.gh_pending() {
            self.gh_read = None;
        }
        // Asked in a moment, so one still out is let go of too: its answer is for no start.
        self.cli_version = None;
    }

    /// The login of the project's own GitHub account its start waits for gh's token of.
    pub fn gh_pending_login(&self) -> Option<&str> {
        self.gh_read.as_ref().filter(|r| r.pending()).map(|r| r.login())
    }

    /// Whether its last session's CLI is still on its way out: hung up, but not reaped yet.
    pub fn reaping(&self) -> bool {
        self.reaper.as_ref().is_some_and(|r| !r.done())
    }

    /// Takes its reaper, for whoever must wait for the CLI off the UI thread.
    pub(super) fn take_reaper(&mut self) -> Option<Reaper> {
        self.reaper.take().filter(|r| !r.done())
    }

    /// Handed off (`ctrl+a t`) or asleep: lets its claim go once its CLI is gone, not before, so
    /// `taskman resume` can't start a second copy on the conversation the pane's CLI is still
    /// ending. A hand-off's owner file says `handed-off` already, which held reads as
    /// `Owner::Stopping`. From `handed_off` and then from every poll, until it's let go.
    pub(super) fn release_handed_off(&mut self) {
        if (self.away == Some(Away::HandedOff) || self.asleep) && !self.reaping() {
            self.hold = None;
        }
    }

    fn jira_ids(&self) -> Option<Vec<String>> {
        self.jira.data.as_ref().map(|i| i.comments.iter().map(|c| c.id.clone()).collect())
    }

    fn gh_ids(&self) -> Option<Vec<String>> {
        self.pr.data.as_ref().map(|pr| match pr {
            Some(pr) => pr
                .comments
                .iter()
                .map(|c| format!("c:{}", c.id))
                .chain(pr.latest_reviews().into_iter().map(|r| format!("r:{}", r.id)))
                .collect(),
            None => Vec::new(),
        })
    }

    /// Whether the panels mark a Jira comment `●`: not read yet, or read on this visit.
    pub fn is_new_jira(&self, id: &str) -> bool {
        self.new_jira().is(id)
    }

    /// `prefixed_id` is `c:<comment id>` or `r:<review id>`.
    pub fn is_new_gh(&self, prefixed_id: &str) -> bool {
        self.new_gh().is(prefixed_id)
    }

    /// What `is_new_jira` reads.
    pub fn new_jira(&self) -> New<'_> {
        New { fresh: &self.fresh_jira, seen: self.t.seen_jira.as_deref() }
    }

    /// What `is_new_gh` reads.
    pub fn new_gh(&self) -> New<'_> {
        New { fresh: &self.fresh_gh, seen: self.t.seen_gh.as_deref() }
    }

    /// Tracker comments, and PR comments and reviews, that arrived since the ticket was last
    /// selected.
    pub fn new_counts(&self) -> (usize, usize) {
        let count = |ids: Option<Vec<String>>, seen: Option<&[String]>| {
            ids.unwrap_or_default().iter().filter(|id| unseen(seen, id)).count()
        };
        (
            count(self.jira_ids(), self.t.seen_jira.as_deref()),
            count(self.gh_ids(), self.t.seen_gh.as_deref()),
        )
    }

    /// The first fetch for a ticket counts everything already there as seen.
    pub(super) fn baseline_seen(&mut self) -> bool {
        let mut changed = false;
        if self.t.seen_jira.is_none()
            && let Some(ids) = self.jira_ids()
        {
            self.t.seen_jira = Some(ids);
            changed = true;
        }
        if self.t.seen_gh.is_none()
            && let Some(ids) = self.gh_ids()
        {
            self.t.seen_gh = Some(ids);
            changed = true;
        }
        changed
    }

    /// Marks every comment and review loaded as read, whatever the panels show: the ticket is
    /// selected. The ones that were new stay marked `●` until it's left. Returns whether
    /// anything changed, to save.
    pub(super) fn mark_seen(&mut self) -> bool {
        let (jira, gh) = (self.jira_ids(), self.gh_ids());
        mark(&mut self.t.seen_jira, &mut self.fresh_jira, jira)
            | mark(&mut self.t.seen_gh, &mut self.fresh_gh, gh)
    }

    /// Leaves the ticket: what arrived while it was selected is read too, and its `●` markers
    /// go. Returns whether anything changed, to save.
    pub(super) fn leave(&mut self) -> bool {
        let changed = self.mark_seen();
        self.clear_fresh();
        changed
    }

    /// Takes the `●` markers off what was read on this visit (`ctrl+a m`); false when none had
    /// one.
    pub(super) fn clear_fresh(&mut self) -> bool {
        let any = !self.fresh_jira.is_empty() || !self.fresh_gh.is_empty();
        self.fresh_jira.clear();
        self.fresh_gh.clear();
        any
    }

    /// Whether a status record is this session's. A CLI runs its SessionEnd hook on the hangup
    /// that stops it, so a record of an earlier start can land after a restart's new session is
    /// running, or after the ticket closed and was added again; taken, it would show the new
    /// session as ended, or hand the new ticket the old conversation to resume. So the hooks
    /// write the start they belong to (their `--launch`, or `TASKMAN_LAUNCH` for a session an older
    /// taskman started), and the pane takes only its own start's
    /// records. Outside (`taskman resume`), or back from there, whatever the hooks write is the
    /// session's; with no session anywhere, nothing is.
    pub(super) fn takes(&self, rec: &Record) -> bool {
        match (&self.session, &rec.launch) {
            (Some(_), Some(launch)) => self.launch.as_ref() == Some(launch),
            // An older hook writes no start.
            (Some(_), None) => true,
            (None, _) => self.away.is_some(),
        }
    }

    /// What the session's hook reported, `selected` saying whether the user is looking at it.
    /// Returns whether it started waiting on the user (`App::started_waiting`).
    pub(super) fn hook_reported(&mut self, rec: Record, selected: bool) -> bool {
        let mut state = AgentState::from(rec.state);
        // A turn's end or start, written beside a prompt that stays open (`hook::still_asked`),
        // which a key here has answered since it was asked: only that is news.
        if state == AgentState::Needs
            && let Some(beside) = rec.beside
            && self.status.answered(rec.ts, rec.tool.as_deref(), rec.input.as_deref())
        {
            state = beside.into();
        }
        // A held approval request outlasts a hook that says working, as another tool's or a
        // subagent's can come before it's answered, and the screen says whether it's being asked.
        // With no screen here only time tells, so there it doesn't.
        let request =
            state == AgentState::Needs && rec.permission() && self.t.cli.reviews_approvals();
        let open = self.status.held() && (request || state == AgentState::Working);
        let screen = self.session.as_ref().filter(|_| open).map(|s| s.screen_text());
        let asked = self.status.state == AgentState::Needs
            && screen.as_ref().is_some_and(|screen| self.t.cli.asks_approval(screen));
        let keeps = asked || (screen.is_some() && !request);
        if asked {
            // The same question, still there: no news.
            state = AgentState::Needs;
        } else if request {
            // Codex runs the hook before its reviewer, which may answer the request instead of the
            // user: working until Codex asks the user (`Status::review`).
            state = AgentState::Working;
            self.status.hold();
        } else if !keeps {
            self.status.drop_review();
        }
        let mut waits = false;
        if state != self.status.state {
            // Claude finished a turn: whatever it did may have changed the ticket or PR.
            if state == AgentState::Done {
                self.jira.request_if_older_than(STALE, false);
                self.pr.request_if_older_than(STALE, false);
            }
            if !selected && matches!(state, AgentState::Needs | AgentState::Done) {
                self.status.seen = false;
            }
            waits = state == AgentState::Needs;
            // A turn ends the cap's grace (`sleep::FRESH`). Not "done": Claude's idle_prompt
            // notification reports that too, for a session waiting on input, which isn't a turn.
            // A turn too short for any poll to see it working counts from its next one.
            if matches!(state, AgentState::Working | AgentState::Needs) {
                self.watch.fresh = false;
            }
            self.status.state = state;
            // A repeated "needs" (Claude's reminder after a prompt) keeps the first one's time.
            self.status.waiting_since =
                (state == AgentState::Needs).then(|| if rec.ts > 0 { rec.ts } else { util::now() });
        }
        // Tasks its CLI left running in the background as a turn ended, which every hook's
        // record repeats until a turn ends with none (`hook::background`): counted from the
        // last record that says so, so the time runs only once no hook comes.
        self.watch.background = rec.background.filter(|tasks| *tasks > 0).map(|_| Instant::now());
        self.status.stopped = if self.t.cli.told_by_hook() {
            // Until the user's next prompt, whatever runs in between: another session's message
            // starts a turn too. The record carries what the Interrupt hook said; what the screen
            // said only taskman knows, so a prompt it hasn't seen ends that.
            let prompt = rec.prompted.is_some() && rec.prompted != self.status.prompted;
            rec.stopped || self.status.stopped && !prompt
        } else {
            // The CLI ending changes nothing about that turn.
            rec.reason == Some(crate::status_file::Reason::Stopped)
                || self.status.stopped && state == AgentState::Exited
        };
        self.status.prompted = rec.prompted.or(self.status.prompted);
        if !keeps {
            self.status.permission = rec.permission();
            self.status.asked_at = rec.permission().then_some(rec.ts);
            self.status.tool = rec.tool;
            self.status.input = rec.input;
            self.status.message = rec.message;
        }
        waits
    }

    /// What a PR lookup found (`pr_lookup`), with the worktree git found for the ticket: shows
    /// the PR, adopts an open PR's branch (not a fork's, whose name its author chose) or forgets
    /// a remembered branch that's gone, and moves a
    /// session that never started into the worktree, unless taskman created one for the ticket
    /// already. Returns whether the ticket changed.
    pub(super) fn take_pr(
        &mut self,
        res: Result<github::Lookup, String>,
        worktree: Option<(PathBuf, String)>,
    ) -> bool {
        let mut changed = false;
        // A sandboxed ticket keeps its folder and its branch, its record's, whatever's found, so
        // its session's work never runs outside the sandbox: neither a PR's branch nor a worktree
        // is taken.
        let own = self.t.sandboxed || self.t.clone_id.is_some();
        let worktree = worktree.filter(|_| !own);
        let res = res.map(|found| {
            self.feed_pr(&found);
            self.own_pr = found.own;
            // Adopt an open PR's branch; forget a remembered branch that's gone. A fork's branch
            // isn't the ticket's: anyone can open a PR that says it closes the issue.
            if let Some(p) = &found.pr
                && !own
                && p.state == PrState::Open
                && !p.cross_repository
                && self.t.branch.is_none()
            {
                self.t.branch = Some(p.head.clone());
                changed = true;
            }
            if found.branch_gone && !own && worktree.is_none() && self.t.branch.is_some() {
                self.t.branch = None;
                changed = true;
            }
            // Keep the note after the branch is forgotten, until a PR replaces it.
            if found.pr.is_some() {
                self.closed_pr = None;
            } else if found.closed.is_some() {
                self.closed_pr = found.closed;
            }
            found.pr
        });
        self.pr.finish(res);
        changed |= self.baseline_seen();
        if let Some((path, branch)) = worktree {
            // The worktree taskman created stays the ticket's, whatever git finds for the key
            // later (a workflow's `change/ENG-52`, which the lookup prefers): closing offers to
            // remove the ticket's worktree with its branch, and that must never be one taskman
            // didn't make. So neither the folder nor the branch moves there, and
            // `created_worktree` never comes to describe another folder.
            let another = self.t.created_worktree && !worktree::same_path(&self.t.cwd, &path);
            if !another && self.t.branch.as_deref() != Some(branch.as_str()) {
                self.t.branch = Some(branch);
                changed = true;
            }
            // A session that has never started can start in the worktree directly.
            if !another
                && self.session.is_none()
                && self.t.session_id.is_none()
                && self.t.cwd != path
            {
                self.t.cwd = path;
                changed = true;
            }
        }
        changed
    }

    /// Whether its session is running a turn or waiting on the user, which a restart would cut
    /// short: `prefix R` asks first.
    pub fn busy(&self) -> bool {
        self.session.as_ref().is_some_and(|s| !s.exited())
            && matches!(self.status.state, AgentState::Working | AgentState::Needs)
    }

    /// Why its worktree (its clone, when sandboxed) couldn't be made, while its session waits for
    /// the user to try again or choose otherwise, as its pane says. None while one is being made.
    /// git's words, or the tracker's: draw it through `untrusted`.
    pub fn stuck(&self) -> Option<&str> {
        let pending = self.t.pending_worktree.as_ref();
        let waits = !self.creating && !self.switching && self.session.is_none();
        pending.and_then(|w| w.error.as_deref()).filter(|_| waits)
    }

    /// Whether it asks the user something: its session does, or it's `stuck`.
    pub fn asks_you(&self) -> bool {
        self.stuck().is_some() || self.status.state == AgentState::Needs && self.needs_attention()
    }

    /// When its session began waiting on the user. None when that isn't known, as for one that's
    /// `stuck`, whose last session may have waited before its worktree went.
    pub fn waiting_since(&self) -> Option<i64> {
        self.status.waiting_since.filter(|_| self.stuck().is_none())
    }

    pub fn needs_attention(&self) -> bool {
        if self.stuck().is_some() {
            return true;
        }
        // Outside, it can still be waiting on you; handed off or back, it waits for Enter alone.
        match self.away {
            Some(Away::Outside) if self.status.state == AgentState::Exited => return false,
            Some(Away::Leaving(_) | Away::HandedOff | Away::Back) => return false,
            _ => {}
        }
        match self.status.state {
            AgentState::Needs => true,
            AgentState::Done | AgentState::Exited => !self.status.seen,
            _ => false,
        }
    }

    /// Whether its card spins as working (`ui::state_badge`), not as handing off: a turn running,
    /// here or in another terminal. A folded project's header and the "N more" rows that hide it
    /// show the spinner too. A session being handed off (`Away::Leaving`) has a spinner of its own
    /// but is left out on purpose: it's waiting for its CLI to quit, not working on a turn.
    pub fn working(&self) -> bool {
        self.status.state == AgentState::Working
            && match self.away {
                None => !self.asleep,
                Some(Away::Outside) => true,
                Some(Away::Leaving(_) | Away::HandedOff | Away::Back) => false,
            }
    }

    /// A title worth showing: the ticket's own (`Ticket::label`), else the tracker summary, else
    /// Claude's window title without its status glyph. None when there's only something generic
    /// like "Claude Code".
    pub fn title(&self) -> Option<String> {
        if let Some(label) = self.t.label.as_deref().filter(|l| !util::blank(l)) {
            return Some(label.to_string());
        }
        if let Some(i) = &self.jira.data
            && !i.summary.trim().is_empty()
        {
            return Some(i.summary.clone());
        }
        let raw = self.window_title();
        let t = raw.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
        let generic = ["Claude Code", "Claude", "Continued conversation", "New conversation"];
        // Claude titles the window with the session's --name, which the card already shows.
        let own_name = t.eq_ignore_ascii_case(&self.t.key);
        (!t.is_empty() && !own_name && !generic.iter().any(|g| t.eq_ignore_ascii_case(g)))
            .then(|| t.to_string())
    }

    /// The session's window title, without the folder Codex adds: it titles the window
    /// "<thread name> | <folder>", or just the folder before the first turn.
    pub fn window_title(&self) -> String {
        let raw = self.session.as_ref().map(|s| s.title()).unwrap_or_default();
        let dir =
            self.t.cwd.file_name().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        strip_folder(&raw, &dir).to_string()
    }

    /// Why the tracker gave this ticket no title and where to fix it, in a line or two for the
    /// title form, for `access`, the ticket's (`App::access`), whatever title the card shows
    /// instead. None when it gave one, with no tracker to ask, and until the first answer. The
    /// tracker panel has the whole of what went wrong.
    pub fn no_tracker_title(&self, access: &Access) -> Option<String> {
        let titled = self.jira.data.as_ref().is_some_and(|i| !i.summary.trim().is_empty());
        if self.t.agent.is_some() || titled {
            return None;
        }
        let settings = keys::chord(",");
        let why = match access {
            Access::NoTracker | Access::Reading => return None,
            Access::NoAccount(provider, _) => {
                format!("No {} account picked. Pick one in settings ({settings})", provider.label())
            }
            Access::Failed(e) => format!("{}. Fix it in settings ({settings})", short_reason(e)),
            Access::Client(client) => match (&self.jira.error, &self.jira.data) {
                // Could be the network as well as the account, so it doesn't promise a fix.
                (Some(e), _) if client.provider().needs_account() && !beyond_settings(e) => {
                    format!("{}. Check settings ({settings})", short_reason(e))
                }
                // No account to change, or changing it wouldn't help or is said already: the
                // error speaks for itself, as with `gh auth login`.
                (Some(e), _) => short_reason(e),
                (None, Some(_)) => "The tracker's answer has no title".to_string(),
                (None, None) => return None,
            },
        };
        Some(format!("{WARNING}{why}"))
    }

    /// Whether the card should say its tracker gave it no title. Otherwise a tracker that can't be
    /// reached leaves a card with its key alone, and nothing says why while the tracker panel is
    /// hidden. A title from anywhere ends it: the title form still says why (`no_tracker_title`).
    pub fn missing_title(&self, access: &Access) -> bool {
        self.title().is_none() && self.no_tracker_title(access).is_some()
    }
}

/// The most columns a ticket's own title keeps: a card shows far fewer, and the find picker and an
/// agent's board a little more.
const LABEL_WIDTH: usize = 200;

/// The most bytes it keeps, as combining marks take bytes and no columns.
const LABEL_BYTES: usize = 800;

/// The most columns of what went wrong the title form shows.
const REASON_WIDTH: usize = 120;

/// The same for an error nothing is added after (`beyond_settings`), so its own fix stays whole.
const OWN_FIX_WIDTH: usize = 150;

/// Where a certificate's error stops saying what's wrong and goes on to what to do.
const NOT_TRUSTED: &str = "doesn't trust";

/// Whether pointing to settings would be wrong for this error: a certificate or a self-hosted Jira,
/// which settings can't fix, or a CAPTCHA, whose message says when to save the account.
fn beyond_settings(error: &str) -> bool {
    [NOT_TRUSTED, "certificate was refused", "is Jira Data Center or Server", "save the account in"]
        .iter()
        .any(|words| error.contains(words))
}

/// Before a reason in the title form. Two spaces: the sign is one column wide, but a terminal that
/// draws it wider covers the first.
const WARNING: &str = "⚠  ";

/// What went wrong, in short, from a tracker's or token's error, which is others' text: on one
/// line, up to where it goes on to explain. A following "run …" or "get …" is kept, as it's the
/// fix, and what's after a colon too, as what comes before one may be no more than the command's
/// name (`gh api graphql: timed out`). Where a variable wasn't set, and the rest, stay in the
/// panel.
fn short_reason(error: &str) -> String {
    let line = untrusted::line(error).replacen(" before it takes another login", "", 1);
    let fix = |at: usize| {
        let rest = &line[at + 2..];
        rest.starts_with("run ") || rest.starts_with("get ")
    };
    let clauses = || line.match_indices("; ").map(|(at, _)| at);
    let clause_end = clauses().find(|&at| !fix(at));
    let cuts =
        [store::NOT_IN_THE_SHELL, store::NOT_IN_THE_SERVICE, " (", ". "].map(|p| line.find(p));
    let trusted = line.find(NOT_TRUSTED).map(|at| at + NOT_TRUSTED.len());
    let cut = cuts.into_iter().flatten().chain(clause_end).chain(trusted).min();
    let clause = line[..cut.unwrap_or(line.len())].trim_end_matches(['.', ':']);
    let fix_at = clauses().find(|&at| at < clause.len() && fix(at));
    let width = if beyond_settings(&line) { OWN_FIX_WIDTH } else { REASON_WIDTH };
    match fit_reason(clause, fix_at, width) {
        short if short.is_empty() => "The tracker's answer was an error".to_string(),
        short => short,
    }
}

/// `clause` in `width` columns, the fix it ends with (from `fix_at`, "; run …") kept whole where
/// that leaves room for some of what's before it: a cut command is no use, so the start is cut
/// instead, as when a long repository name pushes the command past the edge.
fn fit_reason(clause: &str, fix_at: Option<usize>, width: usize) -> String {
    if util::width(clause) <= width {
        return clause.to_string();
    }
    if let Some(at) = fix_at {
        let (what, fix) = clause.split_at(at);
        let what = util::truncate(what, width.saturating_sub(util::width(fix)));
        // Some of what's before it, not just the `…`, however wide its first character.
        if !what.is_empty() && what != "…" {
            let short = format!("{what}{fix}");
            debug_assert!(util::width(&short) <= width, "{short}");
            return short;
        }
    }
    util::truncate(clause, width)
}

/// `text` as a ticket's own title (`Ticket::label`): on one line, without what hides text from a
/// reader, and cut to `LABEL_WIDTH` and `LABEL_BYTES`. None when what's left has nothing to see:
/// all of it, or all the cut keeps, is blank (`util::blank`). A session can write it, so it
/// counts as untrusted however it came.
pub(super) fn clean_label(text: &str) -> Option<String> {
    let label = untrusted::line(text);
    let label = if label_fits(&label) { Some(label) } else { cut_label(&label) };
    label.filter(|l| label_fits(l) && !util::blank(l))
}

/// Whether `label` is within both limits.
fn label_fits(label: &str) -> bool {
    util::width(label) <= LABEL_WIDTH && label.len() <= LABEL_BYTES
}

/// `label`, a clean line too wide or too long, cut to fit and cleaned again (a cut can leave a
/// joiner or a space at its end), ended with `…` where the columns ran out. None when what it
/// keeps is blank. In whole graphemes where it can be: a cut between an emoji and its U+FE0E
/// would leave it a column wider (⌚︎ is one column, ⌚ two), so a title saved again would change.
/// The grapheme at the edge is cut inside only when it couldn't be shown whole even on its own,
/// being wider or longer than the limits allow (a run of Hangul jamo or of prepended marks, a long
/// chain of joined emoji, a letter with hundreds of combining marks), or when nothing visible
/// comes before it, rather than lose the title. Any other, such as a flag, 🏃‍♂ or a Devanagari
/// conjunct, is left out whole: cut, it would draw as something else.
fn cut_label(label: &str) -> Option<String> {
    use unicode_segmentation::UnicodeSegmentation;
    let more = if util::width(label) > LABEL_WIDTH { "…" } else { "" };
    let (cols, bytes) = (LABEL_WIDTH - util::width(more), LABEL_BYTES - more.len());
    let cut = |end: usize| {
        let kept = &label[..end];
        (!util::blank(kept)).then(|| untrusted::line(&format!("{kept}{more}")))
    };
    let (mut used, mut end, mut edge) = (0, 0, "");
    for (at, g) in label.grapheme_indices(true) {
        used += util::width(g);
        if used > cols || at + g.len() > bytes {
            edge = g;
            break;
        }
        end = at + g.len();
    }
    let whole = util::width(edge) <= cols && edge.len() <= bytes;
    if whole && !util::blank(&label[..end]) {
        return cut(end);
    }
    // Inside it, where columns don't add up character by character: the last character's edge
    // where what's saved fits, never before a selector.
    let selector = ['\u{fe0e}', '\u{fe0f}'];
    edge.char_indices()
        .rev()
        .map(|(i, _)| end + i)
        .filter(|&at| at > end && at <= bytes && !label[at..].starts_with(selector))
        .filter_map(cut)
        .find(|l| label_fits(l))
        .or_else(|| cut(end))
}

/// What tells which of a ticket's tracker comments, or of its PR's comments and reviews, the
/// panels mark new: all of it, so the panels' lines can be kept while it hashes the same.
#[derive(Clone, Copy, Hash)]
pub struct New<'a> {
    fresh: &'a [String],
    seen: Option<&'a [String]>,
}

impl New<'_> {
    pub fn is(&self, id: &str) -> bool {
        self.fresh.iter().any(|s| s == id) || unseen(self.seen, id)
    }
}

/// Whether `id` arrived after `seen` was first filled; nothing is new before the first fetch.
fn unseen(seen: Option<&[String]>, id: &str) -> bool {
    seen.is_some_and(|seen| !seen.iter().any(|s| s == id))
}

/// Adds the `ids` loaded to `seen`, and those it didn't have to `fresh`; a first fetch (`seen`
/// None) is all seen, none of it fresh. Added to, never replaced: a fetch that loads fewer (the
/// lookup settling on another PR that mentions the key for a while) would otherwise make
/// the ones it left out new again when they come back.
fn mark(seen: &mut Option<Vec<String>>, fresh: &mut Vec<String>, ids: Option<Vec<String>>) -> bool {
    let Some(ids) = ids else { return false };
    let Some(seen) = seen else {
        *seen = Some(ids);
        return true;
    };
    let new: Vec<String> = ids.into_iter().filter(|id| !seen.contains(id)).collect();
    if new.is_empty() {
        return false;
    }
    fresh.extend(new.iter().cloned());
    seen.extend(new);
    true
}

fn strip_folder<'a>(title: &'a str, dir: &str) -> &'a str {
    if !dir.is_empty() && title.trim() == dir {
        return "";
    }
    title.strip_suffix(&format!(" | {dir}")).unwrap_or(title)
}

/// The file beside a ticket's status file that says its session is asleep, which `taskman status`
/// reads: the hooks' file can't, as the stopped CLI's SessionEnd hook writes "ended" into it.
pub(crate) fn asleep_marker(t: &Ticket) -> PathBuf {
    store::status_file(&t.repo, &t.key).with_extension("asleep")
}

/// Whether closing `tv` may remove its worktree: one taskman created, never the main checkout.
pub(super) fn own_worktree(tv: &TicketView) -> bool {
    tv.t.created_worktree && tv.t.cwd != tv.t.repo
}

/// The head commit of the ticket's merged PR, which vouches for the commits it merged.
pub(super) fn merged_head(tv: &TicketView) -> Option<String> {
    match &tv.pr.data {
        Some(Some(pr)) if pr.state == PrState::Merged && !pr.head_oid.is_empty() => {
            Some(pr.head_oid.clone())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{ago, ticket};
    use crate::github::Lookup;
    use crate::status_file::parse;
    use std::path::Path;
    use std::time::Duration;

    fn viewed() -> TicketView {
        TicketView::new(ticket())
    }

    fn issue(summary: &str) -> Issue {
        Issue { summary: summary.into(), ..Default::default() }
    }

    #[test]
    fn a_tickets_own_title_wins_over_the_trackers() {
        let mut tv = viewed();
        assert_eq!(tv.title(), None);
        tv.jira.finish(Ok(issue("From the tracker")));
        assert_eq!(tv.title().as_deref(), Some("From the tracker"));
        tv.t.label = Some("Mine".into());
        assert_eq!(tv.title().as_deref(), Some("Mine"));
        // tickets.json edited by hand: blank is no title, and nor is what draws nothing.
        tv.t.label = Some("  ".into());
        assert_eq!(tv.title().as_deref(), Some("From the tracker"));
        tv.t.label = Some("\u{301}\u{301} \u{200e}".into());
        assert_eq!(tv.title().as_deref(), Some("From the tracker"));
    }

    #[test]
    fn says_when_the_tracker_gave_no_title() {
        use crate::store::Provider;
        let board = serde_json::from_value(
            serde_json::json!({ "provider": "local", "site": "workplan", "key": "ENG" }),
        )
        .unwrap();
        let client = || {
            Access::Client(
                crate::tracker::Client::new(&board, Path::new("/src/acme"), None).unwrap(),
            )
        };
        let no_account = Access::NoAccount(Provider::Jira, "example".into());
        let failed = Access::Failed("the token command failed".into());
        let mut tv = viewed();
        // Nothing to ask, or nothing heard yet: quiet.
        assert!(!tv.missing_title(&Access::NoTracker));
        assert!(!tv.missing_title(&Access::Reading));
        assert!(!tv.missing_title(&client()));
        // It can't ask.
        assert!(tv.missing_title(&no_account));
        assert!(tv.missing_title(&failed));
        // It asked, and heard no title.
        tv.jira.finish(Err("timed out".into()));
        assert!(tv.missing_title(&client()));
        assert!(!tv.missing_title(&Access::Reading), "still reading the token after a failure");
        tv.jira.finish(Ok(issue("  ")));
        assert!(tv.missing_title(&client()));
        assert_eq!(
            tv.no_tracker_title(&client()).as_deref(),
            Some("⚠  The tracker's answer has no title")
        );
        // A title from anywhere ends it.
        tv.jira.finish(Ok(issue("From the tracker")));
        assert!(!tv.missing_title(&client()));
        assert_eq!(tv.no_tracker_title(&failed), None);
        let mut own = viewed();
        own.t.label = Some("Mine".into());
        assert!(!own.missing_title(&failed));
        // The card's quiet then, but the form still has the reason, short, and where to fix it.
        let settings = keys::chord(",");
        assert_eq!(
            own.no_tracker_title(&failed),
            Some(format!("⚠  the token command failed. Fix it in settings ({settings})"))
        );
        assert_eq!(
            own.no_tracker_title(&no_account),
            Some(format!("⚠  No Jira account picked. Pick one in settings ({settings})"))
        );
        own.jira
            .finish(Err("Jira rejected the credentials (check the email and API token)".into()));
        let jira = Access::Client(crate::tracker::Client::Jira(crate::jira::JiraConfig::new(
            "https://example.invalid",
            "dev@example.com",
            "mock",
        )));
        assert_eq!(
            own.no_tracker_title(&jira),
            Some(format!("⚠  Jira rejected the credentials. Check settings ({settings})"))
        );
        // With no account to change, settings can't fix it, and the error's own fix stays.
        own.jira.finish(Err("gh isn't logged in; run gh auth login".into()));
        assert_eq!(
            own.no_tracker_title(&client()),
            Some("⚠  gh isn't logged in; run gh auth login".to_string())
        );
        // An agent has its name.
        let agent = crate::app::test_support::agent("lead", store::Cli::Claude, None);
        assert!(!TicketView::new(agent).missing_title(&failed));
    }

    #[test]
    fn shortens_a_reason_to_what_went_wrong() {
        for (error, short) in [
            (
                "JIRA_API_TOKEN isn't set in the shell taskman started from: add export \
                 JIRA_API_TOKEN=… to ~/.zshrc, then open a new terminal and start taskman there",
                "JIRA_API_TOKEN isn't set",
            ),
            (
                "JIRA_API_TOKEN isn't set in taskman's background service: add export \
                 JIRA_API_TOKEN=… to ~/.profile, which the service reads as it starts through \
                 sh, then quit taskman and run taskman attach",
                "JIRA_API_TOKEN isn't set",
            ),
            ("the token command failed: locked; see the guide", "the token command failed: locked"),
            (
                "the token command printed no token; see the guide",
                "the token command printed no token",
            ),
            (
                "Jira rejected the credentials (check the email and API token)",
                "Jira rejected the credentials",
            ),
            (
                "ENG-52 not found, or not visible to this account",
                "ENG-52 not found, or not visible to this account",
            ),
            (
                "can't reach example.atlassian.net: no connection (no network); taskman tries again",
                "can't reach example.atlassian.net: no connection",
            ),
            ("Linear rejected the API key.", "Linear rejected the API key"),
            ("Jira answered HTTP 500. Try later", "Jira answered HTTP 500"),
            // The fix is kept, and what follows it isn't.
            ("gh isn't logged in; run gh auth login", "gh isn't logged in; run gh auth login"),
            (
                "gh isn't installed; get it from https://cli.github.com; or skip it",
                "gh isn't installed; get it from https://cli.github.com",
            ),
            (
                "acme/web's organization needs gh's token authorized for its single sign-on; run gh auth refresh -h github.com",
                "acme/web's organization needs gh's token authorized for its single sign-on; run gh auth refresh -h github.com",
            ),
            // Too long, it's what comes before the fix that's cut.
            (
                "acme-corporation-international/frontend-web-application-monorepo's organization needs gh's token authorized for its single sign-on; run gh auth refresh -h github.com",
                "acme-corporation-international/frontend-web-application-monorepo's organization need…; run gh auth refresh -h github.com",
            ),
            // Never cut down to the name of what failed.
            (
                "gh api graphql: timed out after 30s; the next refresh tries again",
                "gh api graphql: timed out after 30s",
            ),
            (
                "GraphQL: API rate limit exceeded for user ID 1. (Try again later)",
                "GraphQL: API rate limit exceeded for user ID 1",
            ),
            (
                "ENG-1 not found: no ENG-1-….md in ~/acme/workplan",
                "ENG-1 not found: no ENG-1-….md in ~/acme/workplan",
            ),
            // What settings can't fix, or says already.
            (
                "example.atlassian.net is Jira Data Center or Server, which taskman doesn't support yet: it works with Jira Cloud only",
                "example.atlassian.net is Jira Data Center or Server, which taskman doesn't support yet: it works with Jira Cloud only",
            ),
            (
                "Jira wants a CAPTCHA solved before it takes another login: log in to example.atlassian.net in a browser, then save the account in Settings or restart taskman",
                "Jira wants a CAPTCHA solved: log in to example.atlassian.net in a browser, then save the account in Settings or restart taskman",
            ),
            // Nothing left hanging where it's cut.
            ("the token command failed: (1) locked", "the token command failed"),
            // Others' text, on one line and clean.
            ("Fix\x1b[31m\nthe\u{200b} token; more", "Fix [31m the token"),
            ("", "The tracker's answer was an error"),
            (" . ", "The tracker's answer was an error"),
        ] {
            assert_eq!(short_reason(error), short, "{error}");
        }
    }

    /// The certificate errors as `net` writes them, however they go on.
    #[test]
    fn a_certificates_reason_stops_at_what_went_wrong() {
        let host = "jira.example.com";
        let unknown = crate::net::certificate_failure(host, "UnknownIssuer");
        let short = "jira.example.com's certificate comes from a CA this machine doesn't trust";
        assert!(unknown.starts_with(short) && unknown.len() > short.len(), "{unknown}");
        assert_eq!(short_reason(&unknown), short);
        for went_on in
            [". SSL_CERT_FILE is set, then restart taskman", ": add the CA", " (no such file)"]
        {
            assert_eq!(short_reason(&format!("{short}{went_on}")), short, "{went_on}");
        }
        let expired = crate::net::certificate_failure(host, "certificate expired");
        assert_eq!(
            short_reason(&expired),
            "jira.example.com's certificate was refused: certificate expired"
        );
        // Settings can't fix these, and a CAPTCHA's says when to save the account.
        for beyond in [unknown.as_str(), expired.as_str()] {
            assert!(beyond_settings(beyond), "{beyond}");
        }
        assert!(beyond_settings(
            "x is Jira Data Center or Server, which taskman doesn't support yet"
        ));
        assert!(beyond_settings("log in to x in a browser, then save the account in Settings"));
        for points in ["Jira rejected the credentials", "can't reach x: no connection"] {
            assert!(!beyond_settings(points), "{points}");
        }
    }

    /// What the form says for them: no pointer to settings, on a Jira project that has an account.
    #[test]
    fn the_form_adds_no_settings_for_what_they_cant_fix() {
        let jira = Access::Client(crate::tracker::Client::Jira(crate::jira::JiraConfig::new(
            "https://example.invalid",
            "dev@example.com",
            "mock",
        )));
        let mut tv = viewed();
        let says = |tv: &mut TicketView, error: &str| {
            tv.jira.finish(Err(error.to_string()));
            tv.no_tracker_title(&jira).unwrap()
        };
        let unknown = crate::net::certificate_failure("jira.example.com", "UnknownIssuer");
        assert_eq!(
            says(&mut tv, &unknown),
            "⚠  jira.example.com's certificate comes from a CA this machine doesn't trust"
        );
        let self_hosted = "jira.example.com is Jira Data Center or Server, which taskman doesn't support yet: it works with Jira Cloud only";
        assert_eq!(says(&mut tv, self_hosted), format!("⚠  {self_hosted}"));
        let captcha = "Jira wants a CAPTCHA solved before it takes another login: log in to jira.example.com in a browser, then save the account in Settings or restart taskman";
        assert!(
            says(&mut tv, captcha).ends_with("save the account in Settings or restart taskman")
        );
        assert!(!says(&mut tv, captcha).contains("Check settings"));
    }

    /// At the form's width, what these errors become takes no more than two rows.
    #[test]
    fn a_reason_stays_on_two_rows() {
        use ratatui::widgets::{Paragraph, Wrap};
        for error in [
            "JIRA_API_TOKEN isn't set in the shell taskman started from: add export",
            "gh isn't logged in; run gh auth login",
            "acme/web's organization needs gh's token authorized for its single sign-on; run gh auth refresh -h github.com",
            "gh api graphql: timed out after 30s; the next refresh tries again",
            "GraphQL: API rate limit exceeded for user ID 1. (Try again later)",
            "can't reach example.atlassian.net: no connection (no network); tries again",
            "ENG-1 not found: no ENG-1-….md in ~/src/acme-web/workplan",
            "jira.example.com's certificate comes from a CA this machine doesn't trust: add the CA to the system's certificate store, or set SSL_CERT_FILE to a file holding it, then restart taskman",
            "jira.example.com's certificate was refused: certificate expired",
            "example.atlassian.net is Jira Data Center or Server, which taskman doesn't support yet: it works with Jira Cloud only",
            "Jira wants a CAPTCHA solved before it takes another login: log in to example.atlassian.net in a browser, then save the account in Settings or restart taskman",
        ] {
            let why = short_reason(error);
            let more = if beyond_settings(error) {
                String::new()
            } else {
                format!(". Check settings ({})", keys::chord(","))
            };
            let note = format!("{WARNING}{why}{more}");
            let rows = Paragraph::new(note.as_str()).wrap(Wrap { trim: false }).line_count(78);
            assert!(rows <= 2, "{rows} rows: {note}");
        }
    }

    #[test]
    fn cleans_a_label() {
        assert_eq!(clean_label("  Fix  the\nlogin\t"), Some("Fix the login".into()));
        assert_eq!(clean_label("\x1b]0;x\x07Fix\u{202e}"), Some("]0;x Fix".into()));
        assert_eq!(clean_label(""), None);
        assert_eq!(clean_label(" \x1b\u{200b}\n"), None);
        assert_eq!(util::width(&clean_label(&"x".repeat(500)).unwrap()), LABEL_WIDTH);
        // Combining marks take bytes and no columns.
        let marks = format!("a{}", "\u{301}".repeat(100_000));
        let label = clean_label(&marks).unwrap();
        assert!(label.len() <= LABEL_BYTES && label.starts_with('a'), "{}", label.len());
        // Nothing to see, whatever it's made of.
        for blank in ["\u{200e}", "\u{301}", "\u{200e}\u{301} \u{200e}"] {
            assert_eq!(clean_label(blank), None, "{blank:?}");
        }
        // The byte cut lands after a joiner here, which cleaning again takes off.
        let joined = "👍\u{200d}".repeat(200);
        let label = clean_label(&joined).unwrap();
        assert!(label.len() <= LABEL_BYTES && !label.ends_with('\u{200d}'), "{label:?}");
        assert_eq!(clean_label(&label), Some(label));
        // At both limits, a byte cut would split ⌚ from its U+FE0E, a column wider then (and
        // shortened again when saved unchanged): the cut keeps whole graphemes.
        let before = format!("{}e{}", "e\u{301}".repeat(198), "\u{301}".repeat(101));
        let text = format!("{before}⌚\u{fe0e}");
        assert_eq!((util::width(&text), before.len()), (LABEL_WIDTH, LABEL_BYTES - 3));
        assert_eq!(util::width("⌚\u{fe0e}"), 1);
        let label = clean_label(&text).unwrap();
        assert_eq!(label, before);
        assert_eq!(clean_label(&label), Some(label));
        // A cut for columns leaves room for its `…` in bytes too.
        let label = clean_label(&format!("{text}x")).unwrap();
        assert_eq!(label, format!("{before}…"));
        assert_eq!((util::width(&label), label.len()), (LABEL_WIDTH, LABEL_BYTES));
        assert_eq!(clean_label(&label), Some(label));
        // A grapheme at the edge is cut inside, not lost, when it couldn't be shown whole or
        // nothing visible comes before it: Hangul jamo join into one (two columns each),
        // prepended marks join what follows, and so do emoji joined by U+200D, whose selectors
        // stay with them (in the last, the byte limit falls between ⌚ and its U+FE0E).
        for text in [
            "\u{1100}".repeat(150),
            format!("Fix {}", "\u{1100}".repeat(150)),
            format!("{}x", "\u{600}".repeat(250)),
            "⌚\u{fe0e}\u{200d}".repeat(100),
            format!("\u{600}\u{600}{}", "⌚\u{fe0e}\u{200d}".repeat(100)),
        ] {
            let label = clean_label(&text).unwrap_or_else(|| panic!("{text:?}"));
            assert!(label_fits(&label) && text.starts_with(label.trim_end_matches('…')));
            assert!(!label.ends_with('⌚'), "{label:?}");
            assert_eq!(clean_label(&label), Some(label));
        }
        // As today's width tables have it: the expected cuts below count on it.
        assert_eq!(util::width("\u{1100}"), 2);
        let jamo = |n| "\u{1100}".repeat(n);
        assert_eq!(clean_label(&jamo(150)), Some(format!("{}…", jamo(99))));
        assert_eq!(clean_label(&format!("Fix {}", jamo(150))), Some(format!("Fix {}…", jamo(97))));
        // A direction mark before it is nothing visible, so it's cut inside as if it came first:
        // this chain fits the bytes on its own (798), but not after the mark.
        let chain = format!("{}⌚\u{fe0e}", "⌚\u{fe0e}\u{200d}".repeat(88));
        assert_eq!(chain.len(), LABEL_BYTES - 2);
        let label = clean_label(&format!("\u{200e}{chain}")).unwrap();
        assert!(label.starts_with("\u{200e}⌚\u{fe0e}") && label_fits(&label), "{label:?}");
        assert_eq!(clean_label(&label), Some(label));
        // One that could be shown whole is left out whole, as the column cut always did, however
        // wide: cut, a flag, an emoji sequence without its U+FE0F (three columns) or a conjunct
        // would draw as something else.
        let x = |n| "x".repeat(n);
        for edge in ["🇬🇷", "🏃\u{200d}♂", "प्रो", "स्त्री"] {
            use unicode_segmentation::UnicodeSegmentation;
            assert_eq!(edge.graphemes(true).count(), 1, "{edge}");
            assert!(util::width(edge) >= 2, "{edge}: {}", util::width(edge));
            assert_eq!(clean_label(&format!("{}{edge}", x(199))), Some(format!("{}…", x(199))));
            let kept = format!("{}{edge}{}", x(190), x(20));
            let label = clean_label(&kept).unwrap();
            assert!(label.starts_with(&format!("{}{edge}", x(190))), "{label:?}");
        }
        // And so is one that runs past the bytes but would fit them on its own: only one that
        // couldn't is cut inside.
        let marks = |n| "\u{301}".repeat(n);
        let euros = "€".repeat(199);
        assert_eq!(clean_label(&format!("{euros}e{}", marks(102))), Some(euros));
        assert_eq!(
            clean_label(&format!("Fix e{}", marks(1000))),
            Some(format!("Fix e{}", marks(397)))
        );
        // A cut that keeps nothing to see loses the title, whatever comes after.
        assert_eq!(clean_label(&format!("{}{}", "\u{301}".repeat(1000), "x".repeat(300))), None);
        // Cut for columns, the `…` leaves 797 bytes, which these 798 of marks don't fit in.
        assert_eq!(clean_label(&format!("{}{}", marks(399), x(300))), None);
    }

    mod labels {
        use super::*;
        use proptest::prelude::*;

        /// Text that runs past both limits, made of what a cut can change: emoji with their
        /// selectors and joiners, combining marks, wide characters and spaces.
        fn long_label() -> impl Strategy<Value = String> {
            let mut parts = [
                "x",
                " ",
                "日",
                "e\u{301}",
                "\u{301}\u{301}\u{301}",
                "⌚\u{fe0e}",
                "⚠\u{fe0f}",
                "👩\u{200d}💻",
                "👍\u{200d}",
                "🇬🇷",
            ]
            .map(String::from)
            .to_vec();
            // One grapheme too wide on its own (240 columns), one too long (900 bytes), and a run
            // that joins what follows.
            parts.extend([
                "\u{1100}".repeat(120),
                "⌚\u{fe0e}\u{200d}".repeat(100),
                "\u{600}".repeat(50),
            ]);
            prop::collection::vec(prop::sample::select(parts), 100..400).prop_map(|v| v.concat())
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(128))]

            /// Whatever a tracker says, the form gets one clean line that says something, of a
            /// bounded width.
            #[test]
            fn a_reason_is_one_short_clean_line(text in "(\\PC|[\\x00-\\x1f\\u{200b}\\u{202e}]){0,300}") {
                let short = short_reason(&text);
                prop_assert!(!short.is_empty() && !short.contains(char::is_control));
                prop_assert!(util::width(&short) <= REASON_WIDTH);
            }

            /// However long the repository's name, the command that fixes it stays whole.
            #[test]
            fn a_reasons_fix_stays_whole(repo in "[a-z0-9-]{1,39}/[a-z0-9._-]{1,100}") {
                let fix = "; run gh auth refresh -h github.com";
                let error = format!(
                    "{repo}'s organization needs gh's token authorized for its single sign-on{fix}"
                );
                let short = short_reason(&error);
                prop_assert!(short.ends_with(fix), "{}", short);
                prop_assert!(util::width(&short) <= REASON_WIDTH);
            }

            /// Whatever comes in, what's saved is one clean line of a bounded width, which
            /// cleaning again leaves as it is.
            #[test]
            fn a_label_is_one_clean_line(text in prop_oneof![
                "(\\PC|[\\x00-\\x1f\\u{200b}\\u{202e}\\u{e0001}]){0,300}".boxed(),
                long_label().boxed(),
            ]) {
                // Lost only when there's nothing to see in what the bytes allowed can keep: fewer
                // when it's cut for columns too, as the `…` takes three.
                let label = clean_label(&text);
                let line = untrusted::line(&text);
                let wide = util::width(&line) > LABEL_WIDTH;
                let bytes = if wide { LABEL_BYTES - '…'.len_utf8() } else { LABEL_BYTES };
                let mut end = line.len().min(bytes);
                while !line.is_char_boundary(end) {
                    end -= 1;
                }
                prop_assert!(label.is_some() || util::blank(&line[..end]), "{:?}", text);
                if let Some(label) = label {
                    prop_assert!(!label.is_empty() && !label.contains(char::is_control));
                    prop_assert!(util::width(&label) <= LABEL_WIDTH);
                    prop_assert!(label.len() <= LABEL_BYTES);
                    prop_assert!(!util::blank(&label));
                    prop_assert_eq!(clean_label(&label), Some(label.clone()));
                }
            }
        }
    }

    #[test]
    fn strips_codex_folder_from_titles() {
        assert_eq!(strip_folder("⠇ Fix login | acme", "acme"), "⠇ Fix login");
        assert_eq!(strip_folder("acme", "acme"), "");
        assert_eq!(strip_folder("✳ Fix login", "acme"), "✳ Fix login");
        assert_eq!(strip_folder("Fix login", ""), "Fix login");
    }

    fn pr(state: &str, head: &str) -> Pr {
        Pr {
            number: 15,
            title: String::new(),
            url: String::new(),
            state: crate::github::PrState::parse(state),
            is_draft: false,
            review_decision: crate::github::Decision::Unset,
            mergeable: crate::github::Mergeable::Unknown,
            head: head.into(),
            cross_repository: false,
            head_oid: String::new(),
            base: "main".into(),
            checks: vec![],
            reviews: vec![],
            comments: vec![],
            threads: Ok(Default::default()),
            stamp: Default::default(),
        }
    }

    fn found(pr: Option<Pr>, closed: Option<u64>, branch_gone: bool) -> Result<Lookup, String> {
        Ok(Lookup { pr, closed, weighed: Vec::new(), elsewhere: false, own: true, branch_gone })
    }

    #[test]
    fn adopts_and_forgets_branches_from_pr_lookups() {
        let mut tv = TicketView::new(ticket());
        // An open PR's branch becomes the ticket's.
        assert!(tv.take_pr(found(Some(pr("OPEN", "eng-52-login")), None, false), None));
        assert_eq!(tv.t.branch.as_deref(), Some("eng-52-login"));
        assert_eq!(tv.pr.data.as_ref().map(|p| p.as_ref().map(|p| p.number)), Some(Some(15)));
        // Once it has one, another PR's head doesn't replace it.
        assert!(!tv.take_pr(found(Some(pr("OPEN", "other")), None, false), None));
        assert_eq!(tv.t.branch.as_deref(), Some("eng-52-login"));
        // A failed lookup keeps what the panel showed.
        assert!(!tv.take_pr(Err("gh: offline".into()), None));
        assert!(tv.pr.data.as_ref().is_some_and(Option::is_some));
        assert_eq!(tv.pr.error.as_deref(), Some("gh: offline"));
        // The branch is gone and its PR was closed: forget the branch, keep a note of the PR,
        // even after the branch is forgotten, until a PR replaces it.
        assert!(tv.take_pr(found(None, Some(14), true), None));
        assert_eq!((tv.t.branch.as_deref(), tv.closed_pr), (None, Some(14)));
        assert!(!tv.take_pr(found(None, None, false), None));
        assert_eq!(tv.closed_pr, Some(14));
        assert!(tv.take_pr(found(Some(pr("OPEN", "eng-52-again")), None, false), None));
        assert_eq!(tv.closed_pr, None);
        // A worktree git found names the branch, even one that looks gone, and a session that
        // never started moves into it.
        let wt = || Some((PathBuf::from("/src/acme-ENG-52"), "eng-52-wt".to_string()));
        assert!(tv.take_pr(found(None, None, true), wt()));
        assert_eq!(tv.t.branch.as_deref(), Some("eng-52-wt"));
        assert_eq!(tv.t.cwd, Path::new("/src/acme-ENG-52"));
        assert!(!tv.take_pr(found(None, None, true), wt()), "already there");
        // One that ran stays where its conversation is.
        let mut tv = TicketView::new(Ticket { session_id: Some("sid".into()), ..ticket() });
        assert!(tv.take_pr(found(None, None, false), wt()));
        assert_eq!(
            (tv.t.cwd.as_path(), tv.t.branch.as_deref()),
            (Path::new("/src/acme"), Some("eng-52-wt"))
        );
    }

    /// A sandboxed ticket's clone is its folder and branch whatever a lookup finds: neither a
    /// PR's branch, nor a worktree git lists for its key, nor a branch said to be gone moves it
    /// (its work stays in its clone). The PR still shows.
    #[test]
    fn a_clone_ticket_keeps_its_folder_and_branch() {
        let clone = PathBuf::from("/src/clones/acme-ENG-52");
        let t = Ticket {
            cwd: clone.clone(),
            branch: Some("eng-52".into()),
            clone_id: Some("0123456789abcdef".into()),
            ..ticket()
        };
        let mut tv = TicketView::new(t);
        let wt = || Some((PathBuf::from("/src/acme-ENG-52"), "eng-52-wt".to_string()));
        tv.take_pr(found(Some(pr("OPEN", "eng-52-login")), None, false), wt());
        tv.take_pr(found(None, Some(14), true), wt());
        tv.take_pr(found(None, None, true), None);
        assert_eq!((&tv.t.cwd, tv.t.branch.as_deref()), (&clone, Some("eng-52")));
        assert_eq!(tv.closed_pr, Some(14));
        // Its clone still being made, it has no branch yet: a PR's isn't taken meanwhile.
        tv.t.branch = None;
        tv.take_pr(found(Some(pr("OPEN", "eng-52-login")), None, false), None);
        assert_eq!(tv.t.branch, None);
    }

    /// A PR from a fork names a branch its author chose, and anyone can open one saying it closes
    /// the issue: it shows in the panel, but the ticket doesn't take its branch.
    #[test]
    fn leaves_a_forks_branch_alone() {
        let mut tv = TicketView::new(ticket());
        let fork = Pr { cross_repository: true, ..pr("OPEN", "eng-52-fix;$(id)") };
        tv.take_pr(found(Some(fork), None, false), None);
        assert_eq!(tv.t.branch, None);
        assert_eq!(tv.pr.data.as_ref().map(|p| p.as_ref().map(|p| p.number)), Some(Some(15)));
        // The same repository's PR is adopted as before.
        assert!(tv.take_pr(found(Some(pr("OPEN", "eng-52-login")), None, false), None));
        assert_eq!(tv.t.branch.as_deref(), Some("eng-52-login"));
    }

    /// A worktree a workflow adds on `change/ENG-52` is what the lookup prefers, but the one
    /// taskman created for the ticket stays the ticket's: closing may remove that one, with its
    /// branch, and must never remove the workflow's.
    #[test]
    fn a_worktree_taskman_created_stays_the_tickets() {
        let own = Ticket {
            cwd: "/src/acme-ENG-52".into(),
            branch: Some("eng-52-login".into()),
            created_worktree: true,
            ..ticket()
        };
        let mut tv = TicketView::new(own.clone());
        // The first lookup counts what's there as seen; the worktree's effect is what's checked.
        tv.take_pr(found(None, None, false), None);
        let other = || Some((PathBuf::from("/src/wf/ENG-52"), "change/ENG-52".to_string()));
        assert!(!tv.take_pr(found(None, None, false), other()));
        assert_eq!(
            (tv.t.cwd.as_path(), tv.t.branch.as_deref(), tv.t.created_worktree),
            (Path::new("/src/acme-ENG-52"), Some("eng-52-login"), true)
        );
        // Its own worktree, listed again with a renamed branch, is still its own.
        let renamed = || Some((PathBuf::from("/src/acme-ENG-52"), "eng-52-login-v2".to_string()));
        assert!(tv.take_pr(found(None, None, false), renamed()));
        assert_eq!(tv.t.branch.as_deref(), Some("eng-52-login-v2"));
        assert!(tv.t.created_worktree);
        // Without one of its own, the ticket moves there, and the folder isn't taskman's.
        let mut tv =
            TicketView::new(Ticket { created_worktree: false, cwd: "/src/acme".into(), ..own });
        assert!(tv.take_pr(found(None, None, false), other()));
        assert_eq!(
            (tv.t.cwd.as_path(), tv.t.branch.as_deref(), tv.t.created_worktree),
            (Path::new("/src/wf/ENG-52"), Some("change/ENG-52"), false)
        );
    }

    fn comment(id: &str) -> crate::tracker::Comment {
        crate::tracker::Comment {
            id: id.into(),
            author: String::new(),
            created: String::new(),
            body: String::new(),
        }
    }

    fn with_activity(comments: &[&str], reviews: &[(&str, &str)]) -> Pr {
        let mut p = pr("OPEN", "eng-52");
        p.comments = comments
            .iter()
            .map(|id| crate::github::PrComment {
                id: id.to_string(),
                author: String::new(),
                when: String::new(),
                body: String::new(),
                url: String::new(),
            })
            .collect();
        p.reviews = reviews
            .iter()
            .map(|(id, author)| crate::github::Review {
                id: id.to_string(),
                author: author.to_string(),
                state: crate::github::ReviewState::Commented,
                when: String::new(),
                body: String::new(),
                url: String::new(),
            })
            .collect();
        p
    }

    #[test]
    fn counts_what_arrived_since_the_panels_last_showed() {
        let mut tv = TicketView::new(ticket());
        assert_eq!(tv.new_counts(), (0, 0), "nothing fetched, nothing new");
        // The first fetch counts what's there as seen.
        tv.jira.finish(Ok(Issue {
            comments: vec![comment("c1"), comment("c2")],
            ..Default::default()
        }));
        tv.pr.finish(Ok(Some(with_activity(&["p1"], &[("r1", "alice")]))));
        assert!(tv.baseline_seen());
        assert!(!tv.baseline_seen(), "only once");
        assert_eq!(tv.new_counts(), (0, 0));
        // A comment on each side, and a review from someone new.
        tv.jira.finish(Ok(Issue {
            comments: vec![comment("c3"), comment("c1"), comment("c2")],
            ..Default::default()
        }));
        tv.pr.finish(Ok(Some(with_activity(&["p2", "p1"], &[("r1", "alice"), ("r2", "bob")]))));
        assert_eq!(tv.new_counts(), (1, 2));
        assert!(tv.is_new_jira("c3") && !tv.is_new_jira("c1"));
        assert!(tv.is_new_gh("c:p2") && tv.is_new_gh("r:r2") && !tv.is_new_gh("r:r1"));
        // Selected: all read at once, and what was new keeps its marker until the ticket is left.
        assert!(tv.mark_seen());
        assert!(!tv.mark_seen(), "nothing more to mark");
        assert_eq!(tv.new_counts(), (0, 0));
        assert!(tv.is_new_jira("c3") && tv.is_new_gh("c:p2") && tv.is_new_gh("r:r2"));
        assert!(!tv.is_new_jira("c1") && !tv.is_new_gh("r:r1"));
        // A comment arriving while it's selected is read too, and marked as well.
        tv.jira.finish(Ok(Issue {
            comments: vec![comment("c4"), comment("c3"), comment("c1"), comment("c2")],
            ..Default::default()
        }));
        assert!(tv.mark_seen());
        assert_eq!(tv.new_counts(), (0, 0));
        assert!(tv.is_new_jira("c4") && tv.is_new_jira("c3"));
        // Leaving takes the markers off; ctrl+a m does it while staying.
        assert!(!tv.leave());
        assert!(!tv.is_new_jira("c4") && !tv.is_new_gh("c:p2"));
        assert!(!tv.clear_fresh(), "no markers left");
    }

    /// A read item never comes back as new, whatever a refresh loads in between: the lookup
    /// settling on another PR for a while, or a fetch that loads fewer.
    #[test]
    fn what_was_read_stays_read_across_refreshes() {
        let mut tv = TicketView::new(ticket());
        tv.jira.finish(Ok(Issue { comments: vec![comment("c1")], ..Default::default() }));
        tv.pr.finish(Ok(Some(with_activity(&["p1"], &[("r1", "alice")]))));
        tv.baseline_seen();
        tv.jira.finish(Ok(Issue {
            comments: vec![comment("c2"), comment("c1")],
            ..Default::default()
        }));
        tv.pr.finish(Ok(Some(with_activity(&["p2", "p1"], &[("r1", "alice")]))));
        assert_eq!(tv.new_counts(), (1, 1));
        tv.leave();
        // Another PR, then none, then the first again; a page of comments without the old ones.
        tv.pr.finish(Ok(Some(with_activity(&["q1"], &[("s1", "carol")]))));
        assert_eq!(tv.new_counts(), (0, 2), "the other PR's are new to the user");
        tv.leave();
        tv.pr.finish(Ok(None));
        tv.jira.finish(Ok(Issue { comments: vec![comment("c2")], ..Default::default() }));
        tv.leave();
        tv.jira.finish(Ok(Issue {
            comments: vec![comment("c2"), comment("c1")],
            ..Default::default()
        }));
        tv.pr.finish(Ok(Some(with_activity(&["p2", "p1"], &[("r1", "alice")]))));
        assert_eq!(tv.new_counts(), (0, 0));
        assert!(!tv.is_new_jira("c1") && !tv.is_new_gh("c:p1") && !tv.is_new_gh("r:r1"));
    }

    #[test]
    fn hooks_set_the_state_and_who_should_look() {
        let rec = |state: &str| {
            parse(&format!(r#"{{"state":"{state}","message":"Run the build","ts":1}}"#)).unwrap()
        };
        // Out of sight, waiting on the user: unseen, and it starts waiting.
        let mut tv = TicketView::new(ticket());
        assert!(tv.hook_reported(rec("needs"), false));
        assert_eq!(
            (tv.status.state, tv.status.seen, tv.status.message.as_str()),
            (AgentState::Needs, false, "Run the build")
        );
        // On screen, the user sees it already; it waits all the same.
        let mut tv = TicketView::new(ticket());
        assert!(tv.hook_reported(rec("needs"), true));
        assert!(tv.status.seen);
        // The same state again is the same wait, and changes nothing about who looked.
        tv.status.seen = true;
        assert!(!tv.hook_reported(rec("needs"), false));
        assert!(tv.status.seen);
        // A finished turn: unseen, not waiting on the user, and the panels refresh what's older
        // than STALE.
        let mut tv = TicketView::new(ticket());
        tv.jira.start(1);
        tv.jira.finish(Ok(Issue::default()));
        tv.pr.start(2);
        tv.pr.finish(Ok(None));
        tv.pr.fetched_at = ago(STALE.as_secs_f32() + 1.0);
        let hour = Duration::from_secs(3600);
        assert!(!tv.hook_reported(rec("done"), false));
        assert_eq!((tv.status.state, tv.status.seen), (AgentState::Done, false));
        assert!(!tv.jira.due(hour) && tv.pr.due(hour));
        // Only a permission prompt is one a key answers.
        let permission =
            parse(r#"{"state":"needs","reason":"permission","message":"","ts":1}"#).unwrap();
        tv.hook_reported(permission, false);
        assert!(tv.status.permission);
        // The wait runs from the first "needs", and the prompt's command is kept.
        let asks = |ts: i64| {
            parse(&format!(
                r#"{{"state":"needs","reason":"permission","tool":"Bash","input":"cargo test","message":"","ts":{ts}}}"#
            ))
            .unwrap()
        };
        let mut tv = TicketView::new(ticket());
        tv.hook_reported(asks(100), false);
        tv.hook_reported(asks(106), false);
        assert_eq!(tv.status.waiting_since, Some(100));
        assert_eq!(tv.status.input.as_deref(), Some("cargo test"));
        tv.hook_reported(rec("working"), false);
        assert_eq!((tv.status.waiting_since, tv.status.input), (None, None));
    }

    /// The cap's grace (`sleep::FRESH`) lasts until the session's first turn, whichever hook
    /// reports it. "done" alone isn't one, as Claude's idle_prompt notification reports it for a
    /// session waiting on input, nor is a session that ended.
    #[test]
    fn a_turn_ends_the_grace() {
        let rec = |state: &str| parse(&format!(r#"{{"state":"{state}","ts":1}}"#)).unwrap();
        let fresh = |t: Ticket| {
            let mut tv = TicketView::new(t);
            tv.watch = Watch::new(Instant::now(), true);
            tv
        };
        let mut tv = fresh(ticket());
        for state in ["idle", "done", "ended"] {
            tv.hook_reported(rec(state), false);
            assert!(tv.watch.fresh, "{state}");
        }
        tv.hook_reported(rec("working"), false);
        assert!(!tv.watch.fresh);
        let mut tv = fresh(ticket());
        tv.hook_reported(rec("needs"), false);
        assert!(!tv.watch.fresh, "a prompt is part of a turn");
        // Codex's reviewer: a permission request shows as working, which is a turn too.
        let mut tv = fresh(Ticket { cli: store::Cli::Codex, ..ticket() });
        let permission =
            parse(r#"{"state":"needs","reason":"permission","message":"","ts":1}"#).unwrap();
        tv.hook_reported(permission, false);
        assert_eq!(tv.status.state, AgentState::Working);
        assert!(!tv.watch.fresh);
    }
}
