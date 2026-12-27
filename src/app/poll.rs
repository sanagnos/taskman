//! Each session's state: the status files its hooks write, read on every poll, and what taskman
//! infers from the screen when no hook fires (interrupts, answered prompts, silent stops). Local
//! files tickets are reread on the same poll, as their files change.

use super::sessions::HAND_OFF_WAIT;
use super::sync::Msg;
use super::{App, Away, Blocked};
use crate::background;
use crate::coding_cli::Approver;
use crate::events_log;
use crate::limits;
use crate::session::Session;
use crate::session_ids::{self, Claim};
use crate::spend;
use crate::status_file::{self, HookState};
use crate::store::{self, Cli, Ticket};
use crate::tracker::Text;
use crate::{local, resume};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

/// A working CLI redraws constantly. This long without output or hook events means it stopped
/// without saying so (see "Inferred states" in docs/design.md).
const SILENT_STOP: Duration = Duration::from_secs(8);

/// After Esc or ctrl+c on a working session, how long to watch for Claude's "Interrupted" line.
const ESC_WINDOW: Duration = Duration::from_secs(5);

/// A working Claude or Codex never went this long without drawing (the longest seen was 1.65 s),
/// so after a key that interrupts or answers a prompt, this much quiet means it isn't working.
const QUIET_AFTER_KEY: Duration = Duration::from_secs(2);

/// How long a Codex approval request is held from "needs you" for its reviewer's status line to
/// show, and how long after that line goes the screen is still watched for Codex's prompt (see
/// "Inferred states" in docs/design.md).
const REVIEW_WAIT: Duration = Duration::from_secs(1);

/// What a session waiting on its CLI's folder-trust question (`Status::trust`) says it needs.
const TRUST_QUESTION: &str = "asks to trust its folder";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AgentState {
    NotStarted,
    Idle,
    Working,
    Needs,
    Done,
    Exited,
}

impl From<HookState> for AgentState {
    fn from(s: HookState) -> Self {
        match s {
            HookState::Working => AgentState::Working,
            HookState::Needs => AgentState::Needs,
            HookState::Done => AgentState::Done,
            HookState::Ended => AgentState::Exited,
            HookState::Idle | HookState::Unknown => AgentState::Idle,
        }
    }
}

impl AgentState {
    /// What the sidebar and the pane header call it, in the words `taskman status` uses.
    pub fn word(self) -> &'static str {
        let hook = match self {
            AgentState::NotStarted => return status_file::NOT_STARTED,
            AgentState::Idle => HookState::Idle,
            AgentState::Working => HookState::Working,
            AgentState::Needs => HookState::Needs,
            AgentState::Done => HookState::Done,
            AgentState::Exited => HookState::Ended,
        };
        hook.word()
    }
}

pub struct Status {
    pub state: AgentState,
    pub message: String,
    /// False when the ticket changed to a state worth looking at while it wasn't selected.
    pub seen: bool,
    pub(super) mtime: Option<SystemTime>,
    /// When the last hook event arrived.
    last_event: Option<Instant>,
    /// When the user pressed Esc or ctrl+c while Claude was working.
    esc_at: Option<Instant>,
    /// Whether the session waits on a permission prompt, which one key answers (the hook's
    /// `reason`), rather than on questions or a plan, which only a hook clears.
    pub permission: bool,
    /// Whether the user stopped its conversation's last turn, as its hook said
    /// (`Reason::Stopped`), or the screen in a Claude Code without that hook. Codex keeps that with
    /// the conversation, asleep and resumed too, and so does taskman for a Claude one.
    pub stopped: bool,
    /// The user's last prompt there, as the hooks' record names it (`Record::prompted`).
    pub(super) prompted: Option<i64>,
    /// When the session began waiting on the user, in seconds since the epoch, from the hook's
    /// record; none when it waits without one having said so (`queue`).
    pub waiting_since: Option<i64>,
    /// The time on the last record of a permission prompt, which a reminder of it moves on, unlike
    /// `waiting_since`, and a turn beside it keeps (`hook::still_asked`): the prompt a key answers.
    pub(super) asked_at: Option<i64>,
    /// What the permission prompt asks to use and run (`Record::tool`, `Record::input`):
    /// untrusted text.
    pub tool: Option<String>,
    pub input: Option<String>,
    /// Whether Tab opened Claude's field for adding to the answer, where digits are text.
    amending: bool,
    /// When a key answered the permission prompt, which no hook reports (`prompt_key`).
    answered_at: Option<Instant>,
    /// How many "Interrupted" lines the screen showed at that key or at Esc, so an old one
    /// doesn't count.
    interrupted_lines: usize,
    /// A Codex approval request its hook reported, shown as working until the screen says
    /// whether its reviewer or the user answers it (`hold`).
    review: Option<Review>,
    /// Whether the session waits on its CLI's question about trusting its folder, which comes
    /// before any hook (`trust`).
    trusting: bool,
}

#[derive(Debug)]
struct Review {
    /// When the hook was read, then when the reviewer's status line last showed.
    since: Instant,
    /// Whether the reviewer's status line has shown.
    by_reviewer: bool,
}

impl Status {
    pub(super) fn new() -> Self {
        Self {
            state: AgentState::NotStarted,
            message: String::new(),
            seen: true,
            mtime: None,
            last_event: None,
            esc_at: None,
            permission: false,
            stopped: false,
            prompted: None,
            waiting_since: None,
            asked_at: None,
            tool: None,
            input: None,
            amending: false,
            answered_at: None,
            interrupted_lines: 0,
            review: None,
            trusting: false,
        }
    }

    /// A key on its way to the session: one that answers a permission prompt makes it working at
    /// once, since no hook says so; Esc or ctrl+c while working starts the interrupt watch.
    /// `interrupted_lines` counts the screen's "Interrupted" lines.
    pub(super) fn key(
        &mut self,
        cli: Cli,
        key: &KeyEvent,
        interrupted_lines: impl FnOnce() -> usize,
    ) {
        if self.state == AgentState::Needs && self.permission {
            match prompt_key(cli, key, self.amending) {
                // Approved or declined; a decline shows as an interrupt (`inferred_state`).
                PromptKey::Answers => {
                    self.state = AgentState::Working;
                    self.answered_at = Some(Instant::now());
                    self.esc_at = None;
                    self.amending = false;
                    self.interrupted_lines = interrupted_lines();
                }
                PromptKey::Amends => self.amending = true,
                PromptKey::Other => {}
            }
        } else if self.state == AgentState::Working && is_interrupt(key) {
            self.esc_at = Some(Instant::now());
            self.answered_at = None;
            self.interrupted_lines = interrupted_lines();
        }
    }

    /// Whether the permission prompt asked at `ts` for `tool` and `input` is the last one here, and
    /// the session has moved on from it: a key answered it.
    pub(super) fn answered(&self, ts: i64, tool: Option<&str>, input: Option<&str>) -> bool {
        self.permission
            && self.state != AgentState::Needs
            && self.asked_at == Some(ts)
            && (self.tool.as_deref(), self.input.as_deref()) == (tool, input)
    }

    /// The session started (again): nothing its last run left counts, but for a stopped turn in a
    /// conversation that's `resumed`.
    pub(super) fn started(&mut self, resumed: bool) {
        self.state = AgentState::Idle;
        self.message.clear();
        self.mtime = None;
        self.last_event = None;
        self.esc_at = None;
        self.permission = false;
        self.stopped &= resumed;
        self.amending = false;
        self.answered_at = None;
        self.review = None;
        self.trusting = false;
    }

    /// A hook of this start has reported: its CLI is up (SessionStart comes first).
    pub(super) fn reported(&self) -> bool {
        self.last_event.is_some()
    }

    /// Whether it waits on its CLI's question about trusting its folder.
    pub(super) fn asks_trust(&self) -> bool {
        self.trusting
    }

    /// Whether Esc or ctrl+c was pressed in its turn a moment ago, and nothing has said yet whether
    /// that stopped it.
    pub(super) fn may_be_stopped(&self) -> bool {
        self.esc_at.is_some_and(|at| at.elapsed() < ESC_WINDOW)
    }

    /// Whether a key that can stop a turn, or decline a prompt and so stop it, is being watched for
    /// what it did.
    fn watches_a_key(&self) -> bool {
        self.may_be_stopped() || self.answered_at.is_some()
    }

    /// A hook wrote the status file: whatever a key or the screen suggested is settled by it.
    fn hook_fired(&mut self) {
        self.last_event = Some(Instant::now());
        self.esc_at = None;
        self.answered_at = None;
        self.amending = false;
        self.review = None;
        self.trusting = false;
    }

    /// A CLI whose reviewer may answer approvals (`Cli::reviews_approvals`) reported one: the
    /// session stays working, with no bell or notification, until `review` finds it's the
    /// user's.
    pub(super) fn hold(&mut self) {
        self.review = Some(Review { since: Instant::now(), by_reviewer: false });
    }

    /// For a held approval request (`hold`) in a working session: who the screen shows answering
    /// it, read by `approver`, applied. Returns whether it's the user's, the session now waiting
    /// on them; `selected` says whether the user is looking at it.
    fn review(&mut self, approver: impl FnOnce() -> Option<Approver>, selected: bool) -> bool {
        if self.state != AgentState::Working {
            self.review = None;
        }
        let Some(r) = self.review.as_mut() else { return false };
        match review_step(r.by_reviewer, r.since.elapsed(), approver()) {
            Step::Hold => false,
            Step::Reviewer => {
                (r.since, r.by_reviewer) = (Instant::now(), true);
                false
            }
            Step::Decided => {
                self.review = None;
                false
            }
            Step::User => {
                self.review = None;
                self.state = AgentState::Needs;
                self.waiting_since = Some(crate::util::now());
                self.seen &= selected;
                true
            }
        }
    }

    /// For a session no hook has reported since it started: whether its CLI asks to trust the
    /// session's folder, read by `asks` (`Cli::asks_trust`), applied and returned when it changed.
    /// The question needs the user; answered, the session is idle until its first hook.
    /// `selected` says whether the user is looking at it.
    fn trust(&mut self, asks: impl FnOnce() -> bool, selected: bool) -> Option<AgentState> {
        let state = if self.trusting { AgentState::Needs } else { AgentState::Idle };
        if self.last_event.is_some() || self.state != state || asks() == self.trusting {
            return None;
        }
        self.trusting = !self.trusting;
        if self.trusting {
            self.state = AgentState::Needs;
            self.message = TRUST_QUESTION.into();
            self.waiting_since = Some(crate::util::now());
            self.seen &= selected;
        } else {
            self.state = AgentState::Idle;
            self.message.clear();
            self.waiting_since = None;
        }
        Some(self.state)
    }

    /// For a working session no hook has stopped: the state the screen shows instead
    /// (`inferred_state`), applied and returned when it changed. `quiet` is how long the session
    /// hasn't drawn, `interrupted_lines` counts the screen's "Interrupted" lines, and `selected`
    /// whether the user is looking at it.
    fn infer(
        &mut self,
        quiet: Duration,
        interrupted_lines: impl FnOnce() -> usize,
        selected: bool,
    ) -> Option<AgentState> {
        let watching = self.watches_a_key();
        let seen = Seen {
            quiet,
            since_event: self.last_event.map(|t| t.elapsed()),
            since_interrupt: self.esc_at.map(|t| t.elapsed()),
            since_answer: self.answered_at.map(|t| t.elapsed()),
            interrupted: watching && interrupted_lines() > self.interrupted_lines,
        };
        let state = inferred_state(&seen)?;
        self.state = state;
        self.esc_at = None;
        self.answered_at = None;
        self.seen = selected || seen.interrupted;
        Some(state)
    }
}

/// Where a held approval request stands (`Status::review`).
#[derive(Debug, PartialEq)]
enum Step {
    /// Too soon to tell.
    Hold,
    /// The reviewer's status line shows: working.
    Reviewer,
    /// The reviewer's line went without Codex's prompt showing: the reviewer approved it, and
    /// the command runs, or declined it, and Codex goes on. Working, and no longer watched.
    Decided,
    /// Codex's prompt shows, or no reviewer took the request: it needs the user.
    User,
}

/// The step for a held approval request whose reviewer's line has shown or not (`by_reviewer`),
/// `since` the hook was read or that line last showed, given who the screen shows answering it.
fn review_step(by_reviewer: bool, since: Duration, approver: Option<Approver>) -> Step {
    match approver {
        Some(Approver::User) => Step::User,
        Some(Approver::Reviewer) => Step::Reviewer,
        None if since < REVIEW_WAIT => Step::Hold,
        None if by_reviewer => Step::Decided,
        None => Step::User,
    }
}

/// What a key does to a permission prompt the session waits on (see "Inferred states" in
/// docs/design.md).
#[derive(Debug, PartialEq)]
enum PromptKey {
    /// It answers the prompt: approves, or declines, which ends the turn.
    Answers,
    /// Claude's Tab: a field for adding to the answer, where digits and letters are text.
    Amends,
    /// Browsing the options, typing, or a key the prompt ignores.
    Other,
}

fn prompt_key(cli: Cli, key: &KeyEvent, amending: bool) -> PromptKey {
    if is_interrupt(key) {
        return PromptKey::Answers;
    }
    if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT) {
        return PromptKey::Other;
    }
    if key.code == KeyCode::Enter {
        return PromptKey::Answers;
    }
    if amending {
        return PromptKey::Other;
    }
    if cli.answers_prompt(key.code) {
        PromptKey::Answers
    } else if cli.amends_prompt(key.code) {
        PromptKey::Amends
    } else {
        PromptKey::Other
    }
}

fn is_interrupt(key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
}

/// What taskman sees of a session the hooks left working, as times since each thing happened.
struct Seen {
    /// Since the session last drew anything.
    quiet: Duration,
    since_event: Option<Duration>,
    /// Since Esc or ctrl+c, while it was working.
    since_interrupt: Option<Duration>,
    /// Since a key answered a permission prompt.
    since_answer: Option<Duration>,
    /// Whether a new "Interrupted" line showed up after either key.
    interrupted: bool,
}

/// The state of a working session that no hook reported, if it changed: the inferences in
/// "Inferred states" in docs/design.md.
fn inferred_state(s: &Seen) -> Option<AgentState> {
    let quiet_since = |at: Option<Duration>| {
        at.is_some_and(|t| t >= QUIET_AFTER_KEY) && s.quiet >= QUIET_AFTER_KEY
    };
    if s.interrupted {
        return Some(AgentState::Done);
    }
    // An approved prompt sets Claude's spinner going at once. Quiet means the key didn't answer
    // and the prompt still waits, so it needs the user again, never "your turn".
    if s.since_answer.is_some() {
        return quiet_since(s.since_answer).then_some(AgentState::Needs);
    }
    // Interrupted before it wrote anything, Claude prints no "Interrupted" line and falls quiet.
    if s.since_interrupt.is_some_and(|t| t < ESC_WINDOW) && quiet_since(s.since_interrupt) {
        return Some(AgentState::Done);
    }
    (s.quiet >= SILENT_STOP && s.since_event.is_none_or(|t| t >= SILENT_STOP))
        .then_some(AgentState::Done)
}

/// At startup, before any session starts: the status files a previous run left describe sessions
/// no longer running, so they go, but first each ticket takes the latest session id from them, in
/// case its conversation changed after taskman last saved (a crash, say). A file at the old path,
/// by key alone, is from a session an older taskman started; it's the ticket's only when no other
/// project has that key.
///
/// None takes one of the chats `closed` says a closed agent left: that agent's last hook may have
/// written after another took its name, and one that had just resumed a chat would lose it for
/// this. So a move to an old chat made with taskman closed (the CLI's own `/resume`) isn't
/// followed; both chats are kept.
///
/// Returns whether a session id changed or a fork ended, either of which needs saving.
pub(super) fn take_leftover_status(
    tickets: &mut [Ticket],
    status: impl Fn(&Ticket) -> PathBuf,
    legacy: impl Fn(&str) -> PathBuf,
    outside: impl Fn(&Ticket) -> bool,
    closed: impl Fn(&str) -> bool,
) -> bool {
    let mut changed = false;
    for i in 0..tickets.len() {
        let t = &tickets[i];
        let paths = [status(t), legacy(&t.key)];
        let unique = tickets.iter().filter(|o| o.key == t.key).count() == 1;
        let latest = paths[..if unique { 2 } else { 1 }]
            .iter()
            .filter_map(|p| status_file::read(p))
            .filter(|r| r.session_id.is_some())
            .max_by_key(|r| r.ts);
        // A session running in another terminal keeps its file, so its state shows at once.
        let keep = outside(t);
        for p in &paths[usize::from(keep)..] {
            remove_status_at(p);
        }
        if let Some(sid) = latest.and_then(|r| r.session_id)
            && (tickets[i].session_id.as_ref() != Some(&sid) || tickets[i].fork.is_some())
            && !session_ids::forks_source(&tickets[i], &sid)
            && (keep || !closed(&sid))
            && session_ids::claim(&*tickets, &tickets[i], &sid) == Claim::Adopt
        {
            // A fork stays one until its own transcript is there (see `App::poll_status`).
            let over = tickets[i].fork.is_some() && tickets[i].cli.has_conversation(&sid);
            if over {
                tickets[i].fork = None;
            }
            changed |= over || tickets[i].session_id.as_ref() != Some(&sid);
            tickets[i].session_id = Some(sid);
        }
    }
    changed
}

/// Removes a closed ticket's status files and the history `ctrl+a v` saved, and its owner file
/// unless someone holds it (`resume::remove`, under its lock): another terminal keeps its claim, so
/// a ticket added again can't start a second copy, and a close's own hold removes the file as it
/// lets go (`Hold::closing`). While another terminal or taskman runs the session, its history
/// stays too. Stop its session first.
pub(super) fn remove_status_files(t: &Ticket) {
    let status = store::status_file(&t.repo, &t.key);
    remove_status_at(&status);
    remove_log_at(&status);
    // Its record of the usage limits goes with the ticket; what it said stays merged into the
    // footer's facts. A start of the session or of taskman keeps it, as it keeps the log. Its
    // record of what it cost goes once the saved ledger has it (`App::remove_files`).
    let _ = std::fs::remove_file(limits::file(&status));
    if !resume::remove(&resume::owner_file(&t.repo, &t.key)).elsewhere() {
        let _ = std::fs::remove_file(store::history_file(&t.repo, &t.key));
    }
}

/// Removes the session's log (`events_log`) beside the status file at `status`, and the turn it
/// noted so far. Only with its ticket: a start of the session, or of taskman, keeps the log.
pub(super) fn remove_log_at(status: &Path) {
    events_log::remove_rewrites(&events_log::log_path(status));
    let _ = std::fs::remove_file(events_log::log_path(status));
    let _ = std::fs::remove_file(events_log::pending_path(status));
}

/// Removes a status file and what's beside it for one start of the session: the refresh signal
/// files, the asleep marker, what it showed (`status_file::shown`), and the wake file with its answer (`ring`).
pub(super) fn remove_status_at(path: &Path) {
    let beside = ["jira", "gh", "asleep", "wake", "woken"].map(|ext| path.with_extension(ext));
    let shown = status_file::shown(path);
    for p in [path.to_path_buf(), shown].into_iter().chain(beside) {
        let _ = std::fs::remove_file(p);
    }
}

impl App {
    pub(super) fn poll_status(&mut self) {
        let mut changed = false;
        let mut handed_off = Vec::new();
        let mut reported = Vec::new();
        let mut waiting = Vec::new();
        // The footer's limits as they stand, to tell whether what's read below changes them. A
        // change that comes with time alone (a reset, a reading growing old) shows with the
        // once-a-second frame, which comes with the status poll after it: up to 1.3 s late.
        let now = crate::util::now();
        let limits_before = self.usage_line(now, usize::MAX);
        let mut turn_ends = Vec::new();
        // The session the user is looking at, whose news they see as it comes.
        let watched = self.in_view();
        for (i, tv) in self.tickets.iter_mut().enumerate() {
            let in_view = watched == Some(i);
            if let Some(Away::Leaving(at)) = tv.away {
                if tv.session.as_mut().is_none_or(Session::ended) || at.elapsed() >= HAND_OFF_WAIT {
                    handed_off.push(i);
                }
            } else if tv.hold.is_some() {
                // Handed off with its CLI still stopping: the claim goes once the CLI is gone.
                tv.release_handed_off();
            } else if tv.preflighting() {
                // Its sandboxed start's preflight holds the claim: its own, not another
                // terminal's, which the owner file can't tell apart.
            } else {
                // Whether another terminal runs it, or ran it and ended (see `resume`).
                let away = match resume::peek(&resume::owner_file(&tv.t.repo, &tv.t.key)) {
                    resume::Owner::Outside(_) | resume::Owner::Taskman(_) => Some(Away::Outside),
                    resume::Owner::Back if tv.away == Some(Away::HandedOff) => {
                        Some(Away::HandedOff)
                    }
                    // The user brought it back, and its start waits for its CLI's version or gh's
                    // token (`start_session`), so the file still says the last run. Marked back
                    // again, that start would be refused.
                    resume::Owner::Back if tv.away.is_none() && tv.start => None,
                    resume::Owner::Back => Some(Away::Back),
                    // `start_session` says why it can't start yet. Stopping is this TUI's own
                    // claim, kept above until the handed-off CLI is gone: nothing new.
                    resume::Owner::Free | resume::Owner::Closing => None,
                    resume::Owner::Stopping => tv.away,
                };
                if away != tv.away {
                    if away == Some(Away::Outside) {
                        // An ended session's screen in the pane would look like the live one.
                        tv.stop_session();
                    }
                    tv.away = away;
                    self.dirty.store(true, Ordering::Relaxed);
                }
            }
            let path = store::status_file(&tv.t.repo, &tv.t.key);
            // A sandboxed session's hooks write its outbox, in its jail, never the status file.
            let outbox = match tv.t.clone_id.as_deref() {
                Some(id) if crate::clone::is_id(id) => {
                    Some(crate::clone::outbox(&store::state_dir(), id))
                }
                // Only an id taskman makes names a folder: a held record's other one, nothing.
                Some(_) => continue,
                None => None,
            };
            let mtime = match &outbox {
                Some(outbox) => outbox_stamp(outbox),
                None => std::fs::metadata(&path).and_then(|m| m.modified()).ok(),
            };
            if mtime.is_some() && mtime != tv.status.mtime {
                tv.status.mtime = mtime;
                let record = match &outbox {
                    Some(outbox) => {
                        let said = crate::outbox::read(outbox);
                        // A turn's end: any change of the counter, never compared by size.
                        if said.stop != tv.outbox_stop {
                            if tv.outbox_stop.is_some() || said.stop.is_some() {
                                turn_ends.push(i);
                            }
                            tv.outbox_stop = said.stop;
                        }
                        let id = tv.t.clone_id.as_deref().unwrap_or_default();
                        let projects = crate::clone::transcripts(&store::state_dir(), id);
                        outbox_record(&said, tv.launch.as_deref(), &projects)
                    }
                    None => status_file::read(&path),
                };
                // A hook of an earlier start can write late (see `takes`): not this session's.
                if let Some(mut rec) = record.filter(|rec| tv.takes(rec)) {
                    tv.status.hook_fired();
                    // Even the id taskman chose, from a fork: it may end the fork (below).
                    if let Some(sid) = rec.session_id.take()
                        && (tv.t.session_id.as_deref() != Some(sid.as_str()) || tv.t.fork.is_some())
                    {
                        reported.push((i, sid));
                    }
                    if tv.hook_reported(rec, in_view) {
                        waiting.push(i);
                    }
                    self.dirty.store(true, Ordering::Relaxed);
                }
            }
            // The hook touches these when Claude uses a Jira tool, or pushes / runs gh.
            let jira_sig =
                std::fs::metadata(path.with_extension("jira")).and_then(|m| m.modified()).ok();
            if jira_sig.is_some() && jira_sig != tv.jira_signal {
                tv.jira_signal = jira_sig;
                tv.jira.request(true);
            }
            let gh_sig =
                std::fs::metadata(path.with_extension("gh")).and_then(|m| m.modified()).ok();
            if gh_sig.is_some() && gh_sig != tv.gh_signal {
                tv.gh_signal = gh_sig;
                tv.pr.request(true);
            }
            // What its conversations cost, as its status line noted it (`spend`): read again
            // when its file changes and merged into the ledger, which counts no reading twice.
            // Looked at before the limits, which the status line saves first: a cost found here
            // then has the limits that came with it on disk already, for the look that follows.
            // The other way round, both written between the two looks would show a cost and no
            // limits until the next poll, which reads as a login that has none
            // (`App::limit_unit`).
            let spend_file = spend::file(&path);
            // A sandboxed session's status line notes them in its outbox, as numbers: kept in a
            // ledger of the ticket's own, as the status line keeps its file. Shown only, never
            // merged: the session writes them, so they count towards no cap and say nothing of
            // the login's unit (`App::sandboxed_spent`).
            if let Some(outbox) = &outbox {
                let stamp = outbox_numbers_stamp(outbox);
                if stamp != tv.spend_stamp {
                    tv.spend_stamp = stamp;
                    if let Some(launch) = &tv.launch {
                        for (conversation, cost) in crate::outbox::costs(outbox) {
                            tv.outbox_spend.note(&spend::key(launch, &conversation), now, cost);
                        }
                    }
                    // Its limits too: they hold no session at a limit (`App::usage_line`).
                    if let (Some(id), Some(reading)) =
                        (&tv.t.clone_id, crate::outbox::limits(outbox, now))
                    {
                        self.sandboxed_limits.insert(id.clone(), reading);
                    }
                }
            }
            let stamp = std::fs::metadata(&spend_file).and_then(|m| m.modified()).ok();
            if outbox.is_none() && stamp != tv.spend_stamp {
                tv.spend_stamp = stamp;
                if let Some(record) = spend::read(&spend_file) {
                    self.cost_seen |= record.rose();
                    self.spend_unsaved |= self.spend.fold(&record);
                }
            }
            // The account's usage limits as this session last read them: its status line saves
            // them, or its hooks (`limits`). Read again only when its file changes, and merged into
            // the facts the footer shows (`limits::Facts`), where it stays whatever becomes of
            // its session.
            let limits_file = limits::file(&path);
            let stamp = std::fs::metadata(&limits_file).and_then(|m| m.modified()).ok();
            if outbox.is_none() && stamp != tv.limits_stamp {
                tv.limits_stamp = stamp;
                if let Some(reading) = limits::read(&limits_file) {
                    self.limits.fold(&reading, now);
                }
            }
            // Whether Codex's reviewer or the user answers an approval request, from the screen.
            // Read only while one is held. A session running outside has no screen here, so no
            // reviewer shows: the request is the user's once `REVIEW_WAIT` is up.
            let cli = tv.t.cli;
            if tv.status.review.is_some()
                && tv.status.review(
                    || tv.session.as_ref().and_then(|s| cli.approver(&s.screen_text())),
                    in_view,
                )
            {
                waiting.push(i);
                self.dirty.store(true, Ordering::Relaxed);
            }
            // A question about trusting the folder comes before any hook: read only until one fires.
            if let Some(s) = tv.session.as_ref().filter(|s| !s.exited())
                && let Some(state) = tv.status.trust(|| cli.asks_trust(&s.screen_text()), in_view)
            {
                if state == AgentState::Needs {
                    waiting.push(i);
                }
                self.dirty.store(true, Ordering::Relaxed);
            }
            // Answered prompts fire no hook, nor do interrupts in a Claude Code before 2.1.335 or
            // of an unknown version: infer them from the screen.
            // Only a key pressed just now: gone quiet long after one, it wasn't that.
            let by_key = tv.status.watches_a_key() && cli.told_by_hook();
            if tv.status.state == AgentState::Working
                && let Some(s) = &tv.session
                && let Some(state) =
                    tv.status.infer(s.quiet_for(), || s.screen_count("Interrupted"), in_view)
            {
                if state == AgentState::Needs {
                    waiting.push(i);
                }
                tv.status.stopped |= by_key && state == AgentState::Done;
                // Stopped with no hook (gone quiet, interrupted): a turn's end too, whose work
                // a sandboxed session's hooks can't bring in from its jail.
                if state == AgentState::Done && tv.t.clone_id.is_some() {
                    turn_ends.push(i);
                }
                self.dirty.store(true, Ordering::Relaxed);
            }
            if tv.session.as_ref().is_some_and(|s| s.exited())
                && tv.status.state != AgentState::Exited
            {
                tv.status.state = AgentState::Exited;
                tv.status.seen = in_view;
                self.dirty.store(true, Ordering::Relaxed);
            }
            tv.note_shown(&path);
            // Ended in the pane: `taskman resume` may take it now.
            if let Some(s) = tv.session.as_mut().filter(|s| s.exited()) {
                // Each poll until the exit's code is known.
                let end = s.end();
                if end != tv.end {
                    tv.end = end;
                    self.dirty.store(true, Ordering::Relaxed);
                }
                tv.hold = None;
                // Not from the state change: a hook may have marked it ended already. Once per
                // ending: the screen only changes with a new session. Never a sandboxed one's:
                // its screen is the session's to write, and the job it names would be stopped by
                // the host's CLI, which runs none of the session's.
                if tv.background.is_none() && !tv.screen_read && tv.t.clone_id.is_none() {
                    tv.screen_read = true;
                    tv.background = tv
                        .session
                        .as_ref()
                        .filter(|_| tv.t.cli.runs_in_background())
                        .map(|s| s.screen_text())
                        .and_then(|screen| {
                            Some(Blocked {
                                id: background::job_id(&screen)?,
                                message: background::message(&screen),
                                stopping: false,
                                error: None,
                            })
                        });
                }
            }
        }
        // A sandboxed session's turns brought in from its clone, as its hooks can't from its jail:
        // each a generation more wanted. Then, for each, what its imports came to (a toast when
        // that's new, the pane's header while it holds), read when its files change, and an
        // import started for what's wanted and not yet brought.
        #[cfg(target_os = "linux")]
        {
            for i in turn_ends {
                self.want_import(i, false);
            }
            for i in 0..self.tickets.len() {
                if self.tickets[i].t.clone_id.is_none() {
                    continue;
                }
                if let Some(note) = self.read_imports(i) {
                    self.warn(note);
                }
                self.import_wanted(i);
            }
            // A closed ticket's clone, once its session's CLI is gone or its last try's wait is
            // up.
            self.advance_closes();
        }
        // No ticket has a clone where sessions aren't sandboxed.
        #[cfg(not(target_os = "linux"))]
        drop(turn_ends);
        for i in handed_off {
            self.handed_off(i);
        }
        for i in waiting {
            self.started_waiting(i);
        }
        for (i, sid) in reported {
            if session_ids::forks_source(&self.tickets[i].t, &sid) {
                continue;
            }
            match session_ids::claim(self.tickets.iter().map(|tv| &tv.t), &self.tickets[i].t, &sid)
            {
                Claim::Adopt => {
                    let t = &mut self.tickets[i].t;
                    // Only once its transcript is there: a fork that ended before its CLI wrote
                    // one has nothing to resume, so its next start forks again.
                    if t.fork.is_some() && t.cli.has_conversation(&sid) {
                        t.fork = None;
                    }
                    t.session_id = Some(sid);
                    changed = true;
                }
                Claim::Conflict { other } if self.tickets[i].switched.as_ref() != Some(&sid) => {
                    let msg = session_ids::switched(&self.tickets[i].t, other, &sid);
                    self.tickets[i].switched = Some(sid);
                    self.warn(msg);
                }
                Claim::Conflict { .. } => {}
            }
        }
        if self.usage_line(now, usize::MAX) != limits_before {
            self.dirty.store(true, Ordering::Relaxed);
        }
        self.save_spend_due();
        changed |= self.poll_local();
        if changed {
            self.save();
        }
        self.note_events(true);
    }

    /// Session `i` just started waiting on the user: the bell if it's out of sight, and a
    /// notification if the user is away from taskman (`notify::wanted`). Once per wait, as a
    /// reminder of the same prompt isn't a change of state.
    pub(super) fn started_waiting(&mut self, i: usize) {
        let tv = &self.tickets[i];
        let why = if tv.status.permission { "a permission prompt" } else { "a question" };
        let text = crate::notify::text(tv.t.display(), why);
        self.call_user(text, self.in_view() == Some(i));
    }

    /// Something started waiting on the user, `selected` saying whether it's the session on
    /// screen: the bell unless it is, and the notification `text` if they're away.
    pub(super) fn call_user(&mut self, text: String, selected: bool) {
        self.bell |= !selected;
        if !crate::notify::wanted(self.config.notify, self.focused, selected) {
            return;
        }
        let (tx, notifier, setting) = (self.tx.clone(), self.notifier.clone(), self.config.notify);
        std::thread::spawn(crate::store::job(move || {
            if notifier(setting, &text) {
                let _ = tx.send(Msg::Notify(text));
            }
        }));
    }

    /// Rereads Local files tickets whose file moved or changed. The files are local, so this runs
    /// on every status poll instead of on a refresh timer: a board is listed again only when one
    /// of its folders changed (`local::Cache`), and a file read again when its own time changed.
    fn poll_local(&mut self) -> bool {
        let mut changed = false;
        for i in 0..self.tickets.len() {
            if self.tickets[i].t.agent.is_some() {
                continue;
            }
            let Some(board) = self.access(&self.tickets[i].t).board().map(Path::to_path_buf) else {
                continue;
            };
            let shown = self.selection_in_sight() == Some(i);
            let files = self.trackers.board_listing(&board);
            let tv = &mut self.tickets[i];
            let forced = std::mem::take(&mut tv.jira.force);
            match local::find_in(files, &tv.t.key, &board) {
                Ok(file) => {
                    let mtime = std::fs::metadata(&file.path).and_then(|m| m.modified()).ok();
                    let seen = Some((file.path.clone(), mtime));
                    if tv.local_file == seen && !forced {
                        continue;
                    }
                    let res = local::read_no_follow(&file.path)
                        .map(|text| local::parse(&text, &file, Text::Plain.render()))
                        .map_err(|e| {
                            format!("couldn't read {}: {e}", local::rel(&board, &file.path))
                        });
                    tv.jira.finish(res);
                    tv.local_file = seen;
                    changed |= tv.baseline_seen();
                    changed |= shown && tv.mark_seen();
                }
                Err(e) => {
                    if tv.jira.error.as_ref() == Some(&e) && tv.jira.data.is_none() {
                        continue;
                    }
                    // The panel shows why, not the file as it was before it went.
                    tv.jira.data = None;
                    tv.jira.error = Some(e);
                    tv.local_file = None;
                }
            }
            self.dirty.store(true, Ordering::Relaxed);
        }
        changed
    }
}

/// When a sandboxed session's outbox last changed, as far as its status goes: the latest of the
/// folder's, its state's and its Stop counter's times.
fn outbox_stamp(outbox: &std::path::Path) -> Option<std::time::SystemTime> {
    let at = |p: &std::path::Path| std::fs::symlink_metadata(p).and_then(|m| m.modified()).ok();
    // The folder's too, which a counter taken away moves.
    at(outbox).max(at(&outbox.join("state"))).max(at(&outbox.join("stop")))
}

/// When anything in a sandboxed session's outbox last changed: the folder's own time, which each
/// write's rename moves, so a cost or limit noted shows without listing the folder.
fn outbox_numbers_stamp(outbox: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::symlink_metadata(outbox).and_then(|m| m.modified()).ok()
}

/// The status record a sandboxed session's outbox stands for (`outbox::read`): its state, the
/// tasks still running, its conversation from its transcripts' names (`projects`), and the start
/// that's running, as nothing of an earlier one writes there once it's gone (`outbox`). None
/// without a state.
fn outbox_record(
    said: &crate::outbox::Said,
    launch: Option<&str>,
    projects: &std::path::Path,
) -> Option<status_file::Record> {
    let state = status_file::HookState::from_word(said.state?);
    Some(status_file::Record {
        state,
        background: said.background.and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0),
        session_id: crate::outbox::latest_conversation(projects),
        launch: launch.map(String::from),
        ts: crate::util::now(),
        ..Default::default()
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{ago, key};

    /// A session waiting on what the hook last wrote.
    fn waiting(record: &str) -> Status {
        let rec = status_file::parse(record).unwrap();
        let mut s = Status::new();
        (s.state, s.permission) = (rec.state.into(), rec.permission());
        s
    }

    #[test]
    fn keys_that_answer_a_permission_prompt() {
        use KeyCode::*;
        let ctrl_c = KeyEvent::new(Char('c'), KeyModifiers::CONTROL);
        for k in [key(Enter), key(Esc), ctrl_c, key(Char('1')), key(Char('4'))] {
            assert_eq!(prompt_key(Cli::Claude, &k, false), PromptKey::Answers, "{k:?}");
        }
        // Browsing the options, and keys Claude's prompt has no use for.
        for k in [
            key(Up),
            key(Down),
            key(Left),
            key(Right),
            key(Char('y')),
            KeyEvent::new(Enter, KeyModifiers::SHIFT),
        ] {
            assert_eq!(prompt_key(Cli::Claude, &k, false), PromptKey::Other, "{k:?}");
        }
        // Tab opens a field where "1n" is text, not answers (Claude 2.1.296).
        assert_eq!(prompt_key(Cli::Claude, &key(Tab), false), PromptKey::Amends);
        for k in [key(Char('1')), key(Char('n')), key(Tab)] {
            assert_eq!(prompt_key(Cli::Claude, &k, true), PromptKey::Other, "{k:?}");
        }
        assert_eq!(prompt_key(Cli::Claude, &key(Enter), true), PromptKey::Answers);
        // Codex: y, n (which declines and fires Interrupt), Enter, Esc; not digits or
        // other letters.
        for k in [key(Enter), key(Esc), key(Char('y')), key(Char('n'))] {
            assert_eq!(prompt_key(Cli::Codex, &k, false), PromptKey::Answers, "{k:?}");
        }
        for k in
            [key(Char('1')), key(Char('p')), key(Char('a')), key(Char('Y')), key(Down), key(Tab)]
        {
            assert_eq!(prompt_key(Cli::Codex, &k, false), PromptKey::Other, "{k:?}");
        }
    }

    #[test]
    fn answering_a_permission_prompt_means_working() {
        for (cli, k) in [
            (Cli::Claude, key(KeyCode::Enter)),
            (Cli::Claude, key(KeyCode::Char('2'))),
            (Cli::Codex, key(KeyCode::Char('y'))),
        ] {
            let mut s = waiting(
                r#"{"state":"needs","reason":"permission","message":"Run the build","ts":1}"#,
            );
            s.key(cli, &key(KeyCode::Down), || 0);
            assert_eq!(s.state, AgentState::Needs);
            s.key(cli, &k, || 1);
            assert_eq!((s.state, s.interrupted_lines), (AgentState::Working, 1));
            assert!(s.answered_at.is_some());
        }
        // After Tab, typing a digit is text; Enter sends the answer.
        let mut s = waiting(r#"{"state":"needs","reason":"permission","message":"","ts":1}"#);
        s.key(Cli::Claude, &key(KeyCode::Tab), || 0);
        s.key(Cli::Claude, &key(KeyCode::Char('1')), || 0);
        assert_eq!(s.state, AgentState::Needs);
        s.key(Cli::Claude, &key(KeyCode::Enter), || 0);
        assert_eq!(s.state, AgentState::Working);
    }

    #[test]
    fn answering_questions_keeps_needs_you() {
        // Claude's AskUserQuestion with three questions and its plan approval, Codex's
        // request_user_input with three: every answer but the last fires no hook, and the last
        // fires PostToolUse. No key clears them; the hook does.
        for record in [
            r#"{"state":"needs","reason":"question","message":"Claude is asking you a question","ts":1}"#,
            r#"{"state":"needs","reason":"question","message":"Claude Code needs your approval for the plan","ts":1}"#,
            // Written by a release before `reason`: treated as a question.
            r#"{"state":"needs","message":"Claude needs your permission to use Bash","ts":1}"#,
        ] {
            for cli in [Cli::Claude, Cli::Codex] {
                let mut s = waiting(record);
                for k in [
                    KeyCode::Enter,
                    KeyCode::Char('2'),
                    KeyCode::Right,
                    KeyCode::Char('y'),
                    KeyCode::Enter,
                    KeyCode::Esc,
                ] {
                    s.key(cli, &key(k), || 0);
                    assert_eq!(s.state, AgentState::Needs, "{record} {k:?}");
                }
            }
        }
    }

    fn seen(quiet: f32) -> Seen {
        Seen {
            quiet: Duration::from_secs_f32(quiet),
            since_event: None,
            since_interrupt: None,
            since_answer: None,
            interrupted: false,
        }
    }

    fn secs(t: f32) -> Option<Duration> {
        Some(Duration::from_secs_f32(t))
    }

    #[test]
    fn approved_prompts_stay_working_and_never_end_the_turn() {
        // Approved: Claude's spinner draws at least every 1.35 s while the tool runs, Codex's
        // every 0.66 s.
        for quiet in [0.05, 1.35, 1.65] {
            assert_eq!(inferred_state(&Seen { since_answer: secs(180.0), ..seen(quiet) }), None);
        }
        // Just pressed, the prompt having been quiet before it: too soon to tell.
        assert_eq!(inferred_state(&Seen { since_answer: secs(0.3), ..seen(20.0) }), None);
        // The key didn't answer and the prompt still waits in silence: needs you again, however
        // long, never "your turn".
        for t in [2.0, 9.0, 600.0] {
            let s = Seen { since_answer: secs(t), since_event: secs(t + 5.0), ..seen(t) };
            assert_eq!(inferred_state(&s), Some(AgentState::Needs));
        }
        // Declined: Claude prints "Interrupted" and fires no hook.
        assert_eq!(
            inferred_state(&Seen { since_answer: secs(0.3), interrupted: true, ..seen(0.2) }),
            Some(AgentState::Done)
        );
    }

    #[test]
    fn interrupts_show_promptly() {
        // After output, "Interrupted" shows 115-270 ms after Esc or ctrl+c.
        let esc = |t: f32, quiet: f32| Seen {
            since_interrupt: secs(t),
            since_event: secs(30.0),
            ..seen(quiet)
        };
        assert_eq!(
            inferred_state(&Seen { interrupted: true, ..esc(0.3, 0.1) }),
            Some(AgentState::Done)
        );
        // Before any output there's no such line: the prompt goes back to the input, then quiet.
        assert_eq!(inferred_state(&esc(1.0, 0.9)), None);
        assert_eq!(inferred_state(&esc(2.1, 2.0)), Some(AgentState::Done));
        // Esc that didn't interrupt (closing a menu, say): Claude goes on drawing.
        assert_eq!(inferred_state(&esc(4.0, 0.5)), None);
        // An old "Interrupted" line doesn't count (`Status::interrupted_lines`), and past the
        // window the silence rule decides.
        assert_eq!(inferred_state(&esc(6.0, 3.0)), None);
        assert_eq!(inferred_state(&esc(9.0, 8.5)), Some(AgentState::Done));
    }

    #[test]
    fn working_sessions_draw_more_often_than_the_silence_rule_allows() {
        // The longest gaps between draws of a working CLI: Claude running a tool 1.35 s, in a
        // network stall 1.43 s, compacting 0.23 s, with a subagent 1.65 s; Codex 0.66 s and 0.57 s.
        for quiet in [1.35, 1.43, 0.23, 1.65, 0.66, 0.57] {
            assert_eq!(inferred_state(&Seen { since_event: secs(120.0), ..seen(quiet) }), None);
        }
        assert!(QUIET_AFTER_KEY.as_secs_f32() > 1.65 && SILENT_STOP > QUIET_AFTER_KEY);
        // Stopped without a hook: quiet, and no hook either, for SILENT_STOP.
        assert_eq!(
            inferred_state(&Seen { since_event: secs(8.0), ..seen(8.0) }),
            Some(AgentState::Done)
        );
        assert_eq!(inferred_state(&Seen { since_event: secs(2.0), ..seen(8.0) }), None);
        assert_eq!(inferred_state(&seen(7.9)), None);
    }

    #[test]
    fn reads_status_files_across_releases() {
        let parse_status = status_file::parse;
        // The format taskman hook has written since v0.1; a background update must not break it.
        let rec = parse_status(r#"{"state":"needs","session_id":"5f0c-11","message":"Claude needs your permission to use Bash","ts":1760000000}"#).unwrap();
        assert_eq!(AgentState::from(rec.state), AgentState::Needs);
        assert_eq!(rec.session_id.as_deref(), Some("5f0c-11"));
        assert_eq!(rec.message, "Claude needs your permission to use Bash");
        // What this release's hook writes, and a newer hook's extra fields.
        let ours = crate::hook::status_record(
            HookState::Done,
            Some("5f0c-11"),
            Some("beta/WP-1"),
            "",
            1760000000,
        )
        .to_string();
        assert_eq!(AgentState::from(parse_status(&ours).unwrap().state), AgentState::Done);
        let newer =
            parse_status(r#"{"state":"working","session_id":null,"message":"","ts":1,"cwd":"/r"}"#)
                .unwrap();
        assert_eq!((newer.state.into(), newer.session_id), (AgentState::Working, None));
        // `reason`: only a permission prompt is one a key answers.
        assert!(
            parse_status(r#"{"state":"needs","reason":"permission","message":"","ts":1}"#)
                .unwrap()
                .permission()
        );
        assert!(
            !parse_status(r#"{"state":"needs","reason":"question","message":"","ts":1}"#)
                .unwrap()
                .permission()
        );
        assert!(!rec.permission());
    }

    #[test]
    fn infers_interrupts_answers_and_silent_stops() {
        let working =
            || Status { state: AgentState::Working, last_event: ago(30.0), ..Status::new() };
        let ms = Duration::from_millis;
        // Not watching for an interrupt, the screen isn't even read; drawing, it's still working.
        let mut s = working();
        assert_eq!(s.infer(ms(100), || unreachable!("not watching"), false), None);
        assert_eq!(s.state, AgentState::Working);
        // Esc, then a new "Interrupted" line: done, and seen, since the user did it.
        let mut s = working();
        s.key(Cli::Claude, &key(KeyCode::Esc), || 1);
        assert_eq!(s.infer(ms(100), || 1, false), None, "only the old line");
        assert_eq!(s.infer(ms(100), || 2, false), Some(AgentState::Done));
        assert!(s.seen && s.esc_at.is_none());
        // Esc before any output prints no line: quiet after it means stopped, which the user
        // sees only if it's on screen.
        for selected in [false, true] {
            let mut s = Status { esc_at: ago(2.5), ..working() };
            assert_eq!(s.infer(ms(2500), || 0, selected), Some(AgentState::Done));
            assert_eq!(s.seen, selected);
        }
        // An answered prompt that stays quiet still waits: needs you again.
        let mut s = Status { state: AgentState::Needs, permission: true, ..Status::new() };
        s.key(Cli::Claude, &key(KeyCode::Enter), || 0);
        assert_eq!(s.state, AgentState::Working);
        s.answered_at = ago(3.0);
        assert_eq!(s.infer(ms(3000), || 0, false), Some(AgentState::Needs));
        assert!(s.answered_at.is_none());
        // Stopped without a hook: SILENT_STOP of quiet with no hook either.
        let mut s = Status { last_event: ago(9.0), ..working() };
        assert_eq!(s.infer(ms(9000), || 0, false), Some(AgentState::Done));
        assert!(!s.seen);
        let mut s = Status { last_event: ago(1.0), ..working() };
        assert_eq!(s.infer(ms(9000), || 0, false), None);
    }

    #[test]
    fn an_approval_needs_you_only_once_it_is_the_users() {
        let (user, reviewer) = (Some(Approver::User), Some(Approver::Reviewer));
        for by_reviewer in [false, true] {
            // Codex's prompt is the user's at once, and the reviewer's line keeps it working.
            for since in [0.1, 5.0] {
                assert_eq!(review_step(by_reviewer, secs(since).unwrap(), user), Step::User);
                assert_eq!(
                    review_step(by_reviewer, secs(since).unwrap(), reviewer),
                    Step::Reviewer
                );
            }
            // Neither shows yet: Codex draws the reviewer's line once the hook has run.
            assert_eq!(review_step(by_reviewer, secs(0.3).unwrap(), None), Step::Hold);
        }
        // No reviewer took it: the prompt is the user's, though not read off the screen.
        assert_eq!(review_step(false, REVIEW_WAIT, None), Step::User);
        // The reviewer's line went with no prompt after it: approved or declined, working.
        assert_eq!(review_step(true, REVIEW_WAIT, None), Step::Decided);
    }

    #[test]
    fn a_held_approval_rings_only_when_it_needs_you() {
        let held = |since: f32, by_reviewer: bool| Status {
            state: AgentState::Working,
            permission: true,
            review: Some(Review { since: ago(since).unwrap(), by_reviewer }),
            ..Status::new()
        };
        // Under review: working, watched until the reviewer's line goes.
        let mut s = held(0.2, false);
        assert!(!s.review(|| Some(Approver::Reviewer), false));
        assert_eq!(s.state, AgentState::Working);
        assert!(
            s.review.as_ref().is_some_and(|r| r.by_reviewer && r.since.elapsed() < REVIEW_WAIT)
        );
        assert!(!s.review(|| None, false));
        let mut s = held(1.5, true);
        assert!(!s.review(|| None, false));
        assert_eq!((s.state, s.review.is_none()), (AgentState::Working, true));
        // Not watched any more, the screen isn't read.
        assert!(!s.review(|| unreachable!("no review"), false));
        // The user's: needs you, unseen while out of sight.
        for (since, by_reviewer, approver) in [
            (1.5, false, None),
            (0.2, false, Some(Approver::User)),
            (0.2, true, Some(Approver::User)),
        ] {
            for selected in [false, true] {
                let mut s = held(since, by_reviewer);
                assert!(s.review(|| approver, selected));
                assert_eq!(
                    (s.state, s.seen, s.review.is_none()),
                    (AgentState::Needs, selected, true)
                );
                assert!(s.waiting_since.is_some());
            }
        }
        // Stopped meanwhile (the session ended, say): no longer held.
        let mut s = Status { state: AgentState::Exited, ..held(1.5, false) };
        assert!(!s.review(|| unreachable!("not working"), false));
        assert!(s.review.is_none());
        // A hook settles it, whatever it says.
        let mut s = held(0.2, false);
        s.hook_fired();
        assert!(s.review.is_none());
    }
}
