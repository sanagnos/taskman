//! The TUI's side of `taskman send`: takes a message for a session, stores it (`message`), and
//! wakes the session with one fixed line. Nothing is ever typed into a session: a key sent to a CLI
//! answers whatever is on its screen, a menu or a permission prompt included.
//!
//! How the wake-up gets there depends on the session (`Step`), looked at afresh on every status
//! poll until its CLI has it. A Codex conversation gets it through Codex's own queue
//! (`Cli::queue_args`), and a session that has had no turn yet has no conversation to queue for, so
//! it starts with the wake-up as its first prompt. A Claude session gets it through a hook of
//! taskman's (`ring`), once it runs and its first hook has reported (`App::hook_step`).
//!
//! A message is done with when it's read, never when its session was told of it: a session that's
//! stopped before it reads, or moves to another conversation, is told again (`App::untell`), and so
//! is every one with a message unread when taskman starts. A second wake-up for a message is
//! harmless, as it finds the message read, and there are `message::MOST_WAKES` at most.

use super::poll::AgentState;
use super::sync::Msg;
use super::{App, Id};
use crate::add::{self, Item, Line, Request};
use crate::events_log::{self, Direction, Message as Logged};
use crate::message::{self, Message, State};
use crate::store::{self, Cli, Ticket};
use crate::{send, untrusted, util};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The most messages waiting to be read by one session: past it, more only pile up.
const MOST_WAITING: usize = 5;
/// The most one session sends another, in how long: two agents that answer each other without end
/// stop here, fast ones at the first and slow ones at the second, and are told to ask the user.
const LIMITS: [(usize, Duration); 2] =
    [(10, Duration::from_secs(10 * 60)), (30, Duration::from_secs(24 * 3600))];
/// How many times a wake-up is tried, and how long after a failure: a conversation that has just
/// begun can take a moment to be one its CLI finds.
const TRIES: u32 = 3;
const RETRY: Duration = Duration::from_secs(2);
/// How long until the next try once `TRIES` have failed, for a message that's kept: its sender was
/// told so, or its session was told of it before.
const RETRY_LATER: Duration = Duration::from_secs(300);
/// How long a session rests with a message unread before it's told once more, by how often it was
/// told: its CLI may have dropped the wake-up, as Codex does when the turn it starts fails. They
/// grow, so that `message::MOST_WAKES` outlast a login or a limit of the CLI's own for hours.
const TELL_AGAIN: [Duration; message::MOST_WAKES as usize - 1] = [
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(2 * 3600),
    Duration::from_secs(6 * 3600),
];
/// How long after it was told a session at rest should have read a message: well over what its
/// CLI takes to look at its queue. And how long one that's down has to start.
const UNREAD: Duration = Duration::from_secs(120);
/// `message::KEEP_SECS` in words.
const KEEP_DAYS: i64 = message::KEEP_SECS / (24 * 3600);
/// How long the CLI's queue command may take.
const QUEUE_WAIT: Duration = Duration::from_secs(10);
/// How long a Claude session's hook has to answer a ring: `TRIES` of them, with the waits between,
/// are over while the sender still waits.
const RING_WAIT: Duration = Duration::from_secs(6);
/// How long after its start a Claude session's first hook should have reported.
const FIRST_HOOK: Duration = Duration::from_secs(20);
/// How many whole seconds of the command's `reply_by` are left when it's answered that the
/// message is still waiting (as `wake::MARGIN`).
const MARGIN: i64 = 3;

/// Runs the CLI's own queue command: the CLI, the ticket's folder, and its arguments.
pub(super) type Queuer =
    dyn Fn(Cli, &std::path::Path, &[String]) -> Result<(), String> + Send + Sync;
/// Tells the session with this status file of a message (`ring::ring`).
pub(super) type Ringer = dyn Fn(&std::path::Path, u64) -> Result<(), String> + Send + Sync;

/// How the session a pane runs began, which says whether its CLI has a conversation to queue for
/// before a hook has said so: Codex runs none until the first prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Opening {
    /// A new conversation with nothing said: the CLI has none until the user types.
    #[default]
    Empty,
    /// A new conversation that started with a prompt of taskman's: message N's wake-up, or what a
    /// fork is told.
    Prompt(Option<u64>),
    /// The ticket's own conversation, carried on.
    Resumed,
}

/// Where a session was told of a message: what holds the wake-up is gone with either.
#[derive(Debug)]
struct Told {
    /// The start of the session it was told in (`TicketView::launch`), or, `down`, the one before
    /// the start that will bring the wake-up out of its CLI's queue.
    launch: Option<String>,
    down: bool,
    /// The conversation, when known.
    thread: Option<String>,
    /// When, or when a turn was last seen running since: the CLI looks at its queue after it.
    at: Instant,
}

/// A message not read yet, and where its wake-up is.
struct Post {
    repo: PathBuf,
    m: Message,
    /// None until its session is told, and again when it has to be told once more.
    told: Option<Told>,
    /// The CLI's queue command runs, or its hook is rung, for this conversation.
    queueing: Option<String>,
    failed: u32,
    /// No try before this.
    retry_at: Option<Instant>,
    /// Its session was in a turn as it was told, or at a prompt, that it reads this only after.
    busy: bool,
    /// It was read. Kept only for its note (`App::notes`), and only in memory: a taskman that
    /// quits sends none, as every session ended with it.
    read: bool,
    /// When this taskman took it in, or last saw its session stopped by the user since.
    since: Instant,
    /// What the user was last told of why it isn't read.
    warned: Option<Stuck>,
    /// The line for its sender's log, until that's written (`App::log_sent`).
    row: Option<Logged>,
}

/// Why a message isn't read, when only the user can do something about it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stuck {
    /// Its session couldn't be told yet: it's at its CLI's login, say, or ended.
    Untold,
    /// The user stopped its last turn, and its CLI holds its queue until their next prompt.
    Stopped,
    /// It rests, told before `TELL_AGAIN`'s next.
    Unread,
    /// Told `message::MOST_WAKES` times.
    GivenUp,
}

/// What a sender is told of a message it had no reply to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Note {
    Needs,
    Ended,
    Finished,
    Unread,
    Stopped,
    Gone,
    Closed,
}

impl Note {
    /// The note about message `id` to `to`: fixed words, a name and a number.
    fn text(self, to: &str, id: u64) -> String {
        match self {
            Note::Needs => format!(
                "{to} needs the user before it can go on, and hasn't replied to message {id}."
            ),
            Note::Ended => format!("{to}'s session ended without a reply to message {id}."),
            Note::Finished => {
                format!("{to} finished the turn it read message {id} in, without a reply.")
            }
            Note::Unread => format!("{to} was told of message {id}, and hasn't read it."),
            Note::Stopped => format!(
                "The user stopped {to}'s last turn, so it reads message {id} only after their \
                 next prompt there."
            ),
            Note::Gone => format!("Message {id} to {to} is gone, and {to} never read it."),
            Note::Closed => format!("{to} was closed without a reply to message {id}."),
        }
    }
}

impl Post {
    fn new(repo: PathBuf, m: Message) -> Self {
        Self {
            repo,
            m,
            told: None,
            queueing: None,
            failed: 0,
            retry_at: None,
            busy: false,
            read: false,
            since: Instant::now(),
            warned: None,
            row: None,
        }
    }

    fn is_for(&self, t: &Ticket) -> bool {
        t.is(&self.repo, &self.m.to)
    }

    /// Whether its session is still to be told of it.
    fn untold(&self) -> bool {
        !self.read && self.told.is_none() && self.m.wakes < message::MOST_WAKES
    }

    /// How long after the last time it's told once more; None once it was told often enough.
    fn tell_again(&self) -> Option<Duration> {
        TELL_AGAIN.get(self.m.wakes.saturating_sub(1) as usize).copied()
    }

    /// Its session's CLI has a wake-up for it.
    fn tell(&mut self, told: Told) {
        self.told = Some(told);
        self.m.wakes += 1;
        // Only the count is saved: one that can't be is a wake-up more after a restart.
        let _ = message::save(&self.repo, &self.m);
    }
}

/// A `taskman send` not answered yet.
struct Sending {
    id: String,
    req: Request,
    /// The message's number, which no other message has.
    message: u64,
    /// When to answer that it's still waiting (as `wake::Waking::until`).
    until: Instant,
}

/// What `taskman send` is doing: see the module.
pub(super) struct Messages {
    /// Oldest first.
    posts: Vec<Post>,
    sending: Vec<Sending>,
    /// Who sent whom one within the longest of `LIMITS`: the project, the sender and the session
    /// it's for.
    sent: Vec<(PathBuf, Option<String>, String, Instant)>,
    pub(super) queue: Arc<Queuer>,
    pub(super) ring: Arc<Ringer>,
}

#[cfg(test)]
impl Messages {
    pub(super) fn queueing(&self) -> bool {
        self.posts.iter().any(|p| p.queueing.is_some())
    }

    /// As though every message told of had been so `UNREAD` ago.
    pub(super) fn told_long_ago(&mut self) {
        for told in self.posts.iter_mut().filter_map(|p| p.told.as_mut()) {
            told.at = told.at.checked_sub(UNREAD).unwrap();
        }
    }

    /// As though the wait after a failed try were over.
    pub(super) fn retry_now(&mut self) {
        self.posts.iter_mut().for_each(|p| p.retry_at = None);
    }

    /// As though every sender had waited for as long as its command does.
    pub(super) fn waited_long(&mut self) {
        self.sending.iter_mut().for_each(|s| s.until = Instant::now());
    }
}

impl Default for Messages {
    fn default() -> Self {
        Self {
            posts: Vec::new(),
            sending: Vec::new(),
            sent: Vec::new(),
            queue: Arc::new(|cli, cwd, args| cli.queue(cwd, args, QUEUE_WAIT)),
            ring: Arc::new(|status, id| crate::ring::ring(status, id, RING_WAIT)),
        }
    }
}

/// What comes next for the oldest message a session hasn't been woken for.
#[derive(Debug, PartialEq)]
enum Step {
    /// Queue the wake-up for this conversation, or ring for it; a session that's down then starts.
    Queue(String),
    /// Start the session: with the wake-up as its first prompt where its CLI has no other way
    /// (`App::opening`), else to ring once it's up.
    Start,
    /// As `Start`, in place of a session that runs but has had no turn and no input: nothing in
    /// it is lost, and nothing else reaches it without typing.
    Restart,
    Wait(Why),
}

/// Why a message waits.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Why {
    /// Its session is starting: on the next poll, or once the user answers its CLI.
    Soon,
    /// The user has typed in a session with no conversation yet: a restart would lose that.
    FirstTurn,
    /// The user stopped its last turn, and the message waits for their next prompt: Codex holds its
    /// queue, and a Claude session isn't rung.
    Stopped,
    /// It can't be told of one (`TicketView::deaf`).
    Deaf,
    /// It runs, and none of its hooks has reported.
    NoHooks,
    /// It was switched to the sandbox since, where nothing tells it of one.
    Sandboxed,
    Worktree,
    Away,
    Review,
    Ended,
    Limit,
}

impl App {
    /// The messages saved for the open sessions, as taskman starts, and what no open one has
    /// left removed.
    pub(super) fn load_messages(&mut self) {
        for tv in &self.tickets {
            for m in message::saved(&tv.t.repo, &tv.t.key) {
                self.messages.posts.push(Post::new(tv.t.repo.clone(), m));
            }
        }
        // These are let go one by one, by what became of them (`settle_read`).
        let held: Vec<u64> = self.messages.posts.iter().map(|p| p.m.id).collect();
        message::sweep(&held, util::now());
    }

    /// A `taskman send` request. One `queued` (taken after its command stopped waiting) is
    /// dropped: the command said taskman may not have it.
    pub(super) fn send_requested(&mut self, id: String, req: Request, queued: bool) {
        if queued {
            return;
        }
        let taken = self.take_message(&req, Instant::now());
        match taken {
            Err(e) => add::reply(&id, &req, &[Line::err(e)]),
            Ok(message) => {
                let left = req.reply_by.saturating_sub(util::now()).saturating_sub(MARGIN).max(0);
                let until = Instant::now() + Duration::from_secs(left.unsigned_abs());
                self.messages.sending.push(Sending { id, req, message, until });
            }
        }
    }

    /// Stores the message `req` holds, once nothing refuses it; its number.
    pub(super) fn take_message(&mut self, req: &Request, now: Instant) -> Result<u64, String> {
        // The command sends one, checked, but anything can write to the inbox.
        let [Item::Send { to, text, from }] = &req.items[..] else {
            return Err("a send holds one message and nothing else".into());
        };
        send::check(text)?;
        let find = |key: &str| self.tickets.iter().position(|tv| tv.t.is(&req.repo, key));
        let Some(i) = find(to) else {
            return Err(format!("{} isn't open in taskman", untrusted::line(to)));
        };
        let shown = self.tickets[i].t.display().to_string();
        if let Some(from) = from {
            let Some(s) = find(from) else {
                return Err("this session's ticket is no longer in taskman".into());
            };
            if s == i {
                return Err("that's this session itself".into());
            }
            if self.sandboxed(&self.tickets[s].t) {
                return Err("a sandboxed session can't message others".into());
            }
            // Two Claude sessions have Claude Code's own messaging, with its own permissions.
            let own = |i: usize| self.tickets[i].t.cli.messages_agents();
            if own(s) && own(i) && !self.sandboxed(&self.tickets[i].t) {
                return Err(format!(
                    "{shown} runs in Claude Code, as this session does: message it as {} with \
                     SendMessage",
                    self.session_name(i)
                ));
            }
        }
        self.refuses_messages(i, now)
            .map_or(Ok(()), |why| Err(format!("{shown} wasn't messaged: {why}")))?;
        let unread = |p: &&Post| !p.read && p.m.note.is_none() && p.is_for(&self.tickets[i].t);
        let waiting = self.messages.posts.iter().filter(unread).count();
        if waiting >= MOST_WAITING {
            return Err(format!(
                "{shown} has {waiting} messages it hasn't read, the most taskman keeps for it: \
                 wait until it has read some"
            ));
        }
        let age = |at: &Instant| now.saturating_duration_since(*at);
        self.messages.sent.retain(|(.., at)| age(at) < LIMITS[1].1);
        let sent: Vec<Duration> = (self.messages.sent.iter())
            .filter(|(repo, by, key, _)| *repo == req.repo && by == from && key == to)
            .map(|(.., at)| age(at))
            .collect();
        // A shell's have the first only: they're the user's own.
        let limits = if from.is_some() { &LIMITS[..] } else { &LIMITS[..1] };
        for &(most, window) in limits.iter().rev() {
            let Some(oldest) = sent.iter().rev().nth(most - 1).filter(|age| **age < window) else {
                continue;
            };
            let words = |d: Duration| match d.as_secs().div_ceil(60) {
                // Under a minute left counts as one.
                ..=1 => "1 minute".to_string(),
                mins @ ..120 => format!("{mins} minutes"),
                mins => format!("{} hours", mins.div_ceil(60)),
            };
            return Err(format!(
                "{shown} has had {most} messages from here in {}, the most taskman passes on; the \
                 next can go in {}. If the two of you are only answering each other, stop. Either \
                 way, tell the user where things stand",
                words(window),
                words(window.saturating_sub(*oldest))
            ));
        }
        let last = self.messages.posts.iter().map(|p| p.m.id).max().unwrap_or(0);
        let by = from.as_deref().map(|key| (key, self.shown_name(&req.repo, key)));
        let by = by.as_ref().map(|(key, name)| (*key, name.as_str()));
        let m = message::store(&req.repo, to, by, None, text, util::now(), last)
            .map_err(|e| format!("the message couldn't be stored: {e}"))?;
        let id = m.id;
        let row = Logged::carried(Direction::Out, Some(&shown), text, m.sent);
        self.messages.sent.push((req.repo.clone(), from.clone(), to.clone(), now));
        let row = from.is_some().then_some(row);
        self.messages.posts.push(Post { row, ..Post::new(req.repo.clone(), m) });
        // A reply to what this session has read from that one: neither needs a note.
        for p in &mut self.messages.posts {
            if p.repo == req.repo && Some(&p.m.to) == from.as_ref() {
                p.m.noted |= p.m.from.as_ref() == Some(to)
                    && (p.read || message::state(&p.repo, &p.m) == State::Read);
            }
        }
        Ok(id)
    }

    /// Why ticket `i`'s session isn't sent messages now, if it isn't.
    fn refuses_messages(&self, i: usize, now: Instant) -> Option<String> {
        match self.message_step(i, now) {
            Step::Wait(
                why @ (Why::Sandboxed
                | Why::Away
                | Why::Review
                | Why::Ended
                | Why::Limit
                | Why::Deaf
                | Why::NoHooks),
            ) => self.why_waits(i, why),
            _ => None,
        }
    }

    /// `why` ticket `i`'s message waits, in words for its sender. None when that won't be long.
    fn why_waits(&self, i: usize, why: Why) -> Option<String> {
        Some(match why {
            Why::Soon => return None,
            Why::Sandboxed => "it runs sandboxed, and a sandboxed session can't be messaged".into(),
            Why::FirstTurn => "the user has typed in its session, which has had no turn yet; it \
                               gets the message after its first"
                .into(),
            Why::Stopped => "the user stopped its last turn, and it reads the message after their \
                             next prompt there"
                .into(),
            Why::Deaf => {
                let why = self.tickets[i].deaf.as_deref().unwrap_or_default();
                format!("its session can't be told of one: {why}")
            }
            Why::NoHooks => "its session can't be told of one, as none of its hooks has run: \
                             they're turned off there (disableAllHooks), or it waits for the user \
                             at a login or a question"
                .into(),
            Why::Worktree => "its session starts once its worktree is made".into(),
            Why::Away => "its session runs in another terminal (taskman resume); the user brings \
                          it back to taskman"
                .into(),
            Why::Review => "what a sandboxed session committed on its branch would run outside \
                            the sandbox, so the user looks at it first"
                .into(),
            Why::Ended => {
                "its session ended; taskman shows the user why, and they start it again".into()
            }
            Why::Limit => self.limit_refusal(self.tickets[i].t.cli),
        })
    }

    /// How ticket `i`'s session is told of a message at `now`. By what taskman knows, never by
    /// what its screen shows.
    fn message_step(&self, i: usize, now: Instant) -> Step {
        let tv = &self.tickets[i];
        if self.sandboxed(&tv.t) {
            return Step::Wait(Why::Sandboxed);
        }
        if tv.away.is_some() {
            return Step::Wait(Why::Away);
        }
        if self.held(tv) || self.stops_at_limit(i, now) {
            return Step::Wait(Why::Limit);
        }
        let known = || match &tv.t.session_id {
            Some(sid) => Step::Queue(sid.clone()),
            None => Step::Wait(Why::Soon),
        };
        if let Some(s) = tv.session.as_ref().filter(|s| !s.exited()) {
            if tv.t.cli.told_by_hook() {
                return self.hook_step(i, now);
            }
            return match tv.opening {
                _ if tv.status.stopped => Step::Wait(Why::Stopped),
                // Its hooks said which conversation it's on.
                _ if tv.status.reported() => known(),
                Opening::Resumed => known(),
                Opening::Prompt(_) => Step::Wait(Why::Soon),
                Opening::Empty if s.typed() => Step::Wait(Why::FirstTurn),
                Opening::Empty => Step::Restart,
            };
        }
        if tv.t.held() {
            return Step::Wait(Why::Review);
        }
        if tv.waiting() {
            return Step::Wait(Why::Worktree);
        }
        if tv.reaping() || tv.preflighting() || tv.start_pending() {
            return Step::Wait(Why::Soon);
        }
        if !tv.dormant() {
            return Step::Wait(Why::Ended);
        }
        if tv.status.stopped {
            return Step::Wait(Why::Stopped);
        }
        match self.resumes(&tv.t) {
            // Its hook watches from its start on.
            Some((sid, _)) if !tv.t.cli.told_by_hook() => Step::Queue(sid.to_string()),
            _ => Step::Start,
        }
    }

    /// `message_step` for ticket `i`'s running session, in a CLI that's told through a hook. Rung
    /// before its first hook reports, it wouldn't hear: Claude Code watches for changes only.
    fn hook_step(&self, i: usize, now: Instant) -> Step {
        let tv = &self.tickets[i];
        if tv.deaf.is_some() {
            return Step::Wait(Why::Deaf);
        }
        if tv.status.stopped {
            return Step::Wait(Why::Stopped);
        }
        if !tv.status.reported() {
            let late = now.saturating_duration_since(tv.watch.started) >= FIRST_HOOK;
            return Step::Wait(if late && !tv.status.asks_trust() {
                Why::NoHooks
            } else {
                Why::Soon
            });
        }
        match &tv.t.session_id {
            // Esc was pressed, and whether it stopped the turn shows in a moment.
            Some(sid) if !tv.status.may_be_stopped() => Step::Queue(sid.clone()),
            _ => Step::Wait(Why::Soon),
        }
    }

    /// How a new session of `t`, which resumes a conversation or not, begins: with the wake-up of
    /// the oldest message waiting for it, when its CLI has no conversation to queue it for.
    pub(super) fn opening(&self, t: &Ticket, resumes: bool) -> Opening {
        if resumes {
            return Opening::Resumed;
        }
        // A fork starts with what it's told of itself, and its messages come after that turn.
        if t.fork.is_some() {
            return Opening::Prompt(None);
        }
        let next = (self.messages.posts.iter())
            .find(|p| p.is_for(t) && p.untold() && !t.cli.told_by_hook());
        next.map_or(Opening::Empty, |p| Opening::Prompt(Some(p.m.id)))
    }

    /// Moves every message on, and answers the sends that have waited for that. Runs on every
    /// status poll, after the hooks' reports and the inbox are read.
    pub(super) fn deliver_messages(&mut self) {
        if self.messages.posts.is_empty() && self.messages.sending.is_empty() {
            return;
        }
        let now = Instant::now();
        self.opened();
        self.untell(now);
        self.notes(now);
        self.settle_read(util::now());
        for i in 0..self.tickets.len() {
            let t = &self.tickets[i].t;
            // One at a time, in the order they were sent.
            let next = self.messages.posts.iter().position(|p| p.is_for(t) && p.untold());
            let Some(n) = next else { continue };
            let post = &self.messages.posts[n];
            if post.queueing.is_some() || post.retry_at.is_some_and(|at| now < at) {
                continue;
            }
            match self.message_step(i, now) {
                Step::Queue(thread) => self.queue_wake_up(i, n, &thread),
                Step::Start => self.start_for_message(i),
                Step::Restart => {
                    // Looked at just now, on the thread every key goes through: nothing can have
                    // been typed since.
                    let tv = &mut self.tickets[i];
                    tv.stop_session();
                    tv.status.state = AgentState::NotStarted;
                    self.start_for_message(i);
                }
                // Found out only once it ran: its sender hears that it wasn't sent.
                Step::Wait(why @ (Why::Deaf | Why::NoHooks)) => {
                    let id = self.messages.posts[n].m.id;
                    let waited_for = self.messages.sending.iter().any(|s| s.message == id);
                    if waited_for
                        && self.messages.posts[n].m.wakes == 0
                        && let Some(why) = self.why_waits(i, why)
                    {
                        let to = untrusted::line(self.tickets[i].t.display());
                        self.finish_message(id, Line::err(format!("{to} wasn't messaged: {why}")));
                    }
                }
                Step::Wait(_) => {}
            }
        }
        self.answer_sends(now);
        self.log_sent();
    }

    /// Adds each message to its sender's log once it can't end in the sender being told that it
    /// wasn't sent: its session was told of it or read it, or its sender was told that it's kept.
    /// Its reader's log gets its own line, as it's read (`mcp`).
    fn log_sent(&mut self) {
        for p in &mut self.messages.posts {
            let waited_for = self.messages.sending.iter().any(|s| s.message == p.m.id);
            if p.m.wakes == 0 && !p.read && waited_for {
                continue;
            }
            let Some((row, from)) = p.row.take().zip(p.m.from.as_ref()) else { continue };
            // Closed since, its log is gone.
            if self.tickets.iter().any(|tv| tv.t.is(&p.repo, from)) {
                let log = events_log::log_path(&store::status_file(&p.repo, from));
                let _ = events_log::append_message_at_once(&log, &row);
            }
        }
    }

    /// Asks for ticket `i`'s session, which is down, as a wake does: `ensure_selected_session`
    /// starts it, once its last CLI is gone.
    fn start_for_message(&mut self, i: usize) {
        let tv = &mut self.tickets[i];
        (tv.start, tv.woken) = (true, true);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Notes the wake-ups sessions started with, once a hook of that start reports: Codex runs
    /// its first as the prompt is taken, and not while its question about the folder waits.
    fn opened(&mut self) {
        for tv in &mut self.tickets {
            if let Opening::Prompt(Some(id)) = tv.opening
                && tv.status.reported()
                && let Some(p) = self.messages.posts.iter_mut().find(|p| p.m.id == id && !p.read)
            {
                tv.opening = Opening::Prompt(None);
                p.tell(Told {
                    launch: tv.launch.clone(),
                    down: false,
                    thread: tv.t.session_id.clone(),
                    at: Instant::now(),
                });
            }
        }
    }

    /// Forgets that a session was told of a message it hasn't read, once what it was told in is
    /// over: its session ended or was started again, or is on another conversation (Codex's
    /// `/new`), the start it was to be told in never came, or it has rested for as long as
    /// `TELL_AGAIN` gives it. It's then told again, as a session is the first time. The user hears
    /// when it's theirs to do something about, a message that couldn't be told of included.
    pub(super) fn untell(&mut self, now: Instant) {
        let mut stuck = Vec::new();
        for p in self.messages.posts.iter_mut().filter(|p| !p.read) {
            let Some(tv) = self.tickets.iter().find(|tv| p.is_for(&tv.t)) else { continue };
            let running = tv.session.as_ref().is_some_and(|s| !s.exited());
            // Its CLI holds what's queued until the user's next prompt, asleep and resumed too:
            // one it was told of stays told, and one it wasn't is told then.
            if tv.status.stopped {
                // One that can't be told after that is news of its own, a while after.
                p.since = now;
                if let Some(told) = &mut p.told {
                    told.at = now;
                    if running {
                        (told.launch, told.down) = (tv.launch.clone(), false);
                    }
                }
                if p.warned != Some(Stuck::Stopped) {
                    p.warned = Some(Stuck::Stopped);
                    stuck.push((p.m.id, untrusted::line(tv.t.display()), Stuck::Stopped));
                }
                continue;
            }
            let again = p.tell_again();
            let Some(told) = &mut p.told else {
                let waited = now.saturating_duration_since(p.since) >= TELL_AGAIN[0];
                // The user has heard of a queue that fails.
                let news = matches!(p.warned, None | Some(Stuck::Stopped));
                if waited && news && p.failed == 0 {
                    let why = if again.is_some() { Stuck::Untold } else { Stuck::GivenUp };
                    p.warned = Some(why);
                    stuck.push((p.m.id, untrusted::line(tv.t.display()), why));
                }
                continue;
            };
            if told.down && running && tv.launch != told.launch {
                (told.launch, told.down) = (tv.launch.clone(), false);
            }
            if running && matches!(tv.status.state, AgentState::Working | AgentState::Needs) {
                told.at = now;
            }
            let rested = now.saturating_duration_since(told.at);
            let over = if told.down {
                !running && !tv.start && !tv.reaping() && rested >= UNREAD
            } else if !running && tv.asleep && rested >= UNREAD {
                // Put to sleep with the message unread: starting it for that at once would only
                // use up the times it's told. The user starting it tells it.
                again.is_none_or(|wait| rested >= wait)
            } else if !running
                || tv.launch != told.launch
                || (told.thread.is_some() && told.thread != tv.t.session_id)
            {
                true
            } else {
                again.is_some_and(|wait| rested >= wait)
            };
            if over {
                p.told = None;
            }
            let why = if again.is_some() { Stuck::Unread } else { Stuck::GivenUp };
            let due = rested >= TELL_AGAIN[0] || over && again.is_none();
            if due && p.warned != Some(why) {
                p.warned = Some(why);
                stuck.push((p.m.id, untrusted::line(tv.t.display()), why));
            }
        }
        for (id, to, why) in stuck {
            let known = self.cant_reach(id, now);
            self.warn(match why {
                Stuck::Untold if known.is_some() => {
                    format!("Message {id} still waits for {to}: {}", known.unwrap_or_default())
                }
                Stuck::Untold => format!(
                    "Message {id} still waits for {to}, whose session hasn't taken it: look there \
                     for a login, a question or a limit"
                ),
                Stuck::Stopped => format!(
                    "Message {id} waits for {to}: you stopped its turn, so it reads the message \
                     after your next prompt there"
                ),
                Stuck::Unread => format!(
                    "{to} was told of message {id} and hasn't read it: look there for an error, a \
                     login or a limit. It's told again later"
                ),
                Stuck::GivenUp => format!(
                    "{to} hasn't read message {id}, and isn't told of it again: ask it there to \
                     read message {id}"
                ),
            });
        }
    }

    /// Why the session message `id` is for can't be told of any, when it's known.
    fn cant_reach(&self, id: u64, now: Instant) -> Option<String> {
        let p = self.messages.posts.iter().find(|p| p.m.id == id)?;
        let i = self.tickets.iter().position(|tv| p.is_for(&tv.t))?;
        match self.message_step(i, now) {
            Step::Wait(why @ (Why::Sandboxed | Why::Deaf | Why::NoHooks)) => self.why_waits(i, why),
            _ => None,
        }
    }

    /// Lets go of the messages that were read, of those too old to be, and of those whose text is
    /// gone without having been read.
    fn settle_read(&mut self, now: i64) {
        let mut done = Vec::new();
        for p in self.messages.posts.iter().filter(|p| !p.read) {
            let (id, to) = (p.m.id, untrusted::line(&self.shown_name(&p.repo, &p.m.to)));
            let line = match message::state(&p.repo, &p.m) {
                State::Read => Line::ok(format!("{to} has read message {id}")),
                State::Gone => {
                    Line::err(format!("Message {id} to {to} was lost: its text is gone"))
                }
                State::Waits if now.saturating_sub(p.m.sent) <= message::KEEP_SECS => continue,
                State::Waits => Line::err(format!(
                    "{to} never read message {id} in {KEEP_DAYS} days: it's dropped"
                )),
            };
            done.push((id, line));
        }
        for (id, line) in done {
            // Its sender's command may long have been answered: an agent in Codex gets a note,
            // unless it had one, and the user hears for any other.
            if !line.ok {
                self.note(id, Note::Gone);
                self.warn(line.text.clone());
            }
            self.finish_message(id, line);
        }
    }

    /// What the session `key` in `repo` is called, or its key once it's closed.
    fn shown_name(&self, repo: &std::path::Path, key: &str) -> String {
        let tv = self.tickets.iter().find(|tv| tv.t.is(repo, key));
        tv.map_or_else(|| key.to_string(), |tv| tv.t.display().to_string())
    }

    /// Tells the senders of messages that had no reply, one note for each message, once its
    /// session needs the user, has ended, has finished the turn it read it in, or rests without
    /// having read it. Before this pass's reads are taken in, so the state gone by is a later look
    /// than the one that found the message read, never one from before that turn.
    fn notes(&mut self, now: Instant) {
        let mut due = Vec::new();
        for p in self.messages.posts.iter().filter(|p| !p.m.noted && self.noted_to(p).is_some()) {
            let Some(tv) = self.tickets.iter().find(|tv| p.is_for(&tv.t)) else { continue };
            let ended = tv.session.as_ref().is_none_or(|s| s.exited());
            let note = match tv.status.state {
                _ if tv.status.stopped && !p.read => Note::Stopped,
                AgentState::Needs => Note::Needs,
                AgentState::Exited if ended => Note::Ended,
                AgentState::Done | AgentState::Idle if p.read => Note::Finished,
                // At rest, with its CLI's queue looked at: the user stopped that turn, say.
                AgentState::Done | AgentState::Idle
                    if (p.told.as_ref())
                        .is_some_and(|t| now.saturating_duration_since(t.at) >= UNREAD) =>
                {
                    Note::Unread
                }
                _ => continue,
            };
            due.push((p.m.id, note));
        }
        for (id, note) in due {
            self.note(id, note);
        }
        // Read, and with no note to come: its sender had it, or is gone.
        let over = |p: &Post| p.read && (p.m.noted || self.noted_to(p).is_none());
        let over: Vec<u64> =
            self.messages.posts.iter().filter(|p| over(p)).map(|p| p.m.id).collect();
        self.messages.posts.retain(|p| !over.contains(&p.m.id));
    }

    /// The agent to send a note about `p`, while the ticket it's to is open.
    fn noted_to(&self, p: &Post) -> Option<usize> {
        let ticket = self.tickets.iter().any(|tv| p.is_for(&tv.t) && tv.t.agent.is_none());
        self.agent_behind(p).filter(|_| ticket)
    }

    /// The agent `p` is a message of its own from. A ticket's reply
    /// sets off no note, or each exchange would end with one; a note never does, or two could go
    /// on without end.
    fn agent_behind(&self, p: &Post) -> Option<usize> {
        let from = p.m.from.as_ref().filter(|_| p.m.note.is_none())?;
        let i = self.tickets.iter().position(|tv| tv.t.is(&p.repo, from))?;
        self.tickets[i].t.agent.is_some().then_some(i)
    }

    /// Sends the one `note` about message `id`, unless its sender can't be messaged now: a
    /// session the user ended isn't started for it.
    fn note(&mut self, id: u64, note: Note) {
        let Some(n) = self.messages.posts.iter().position(|p| p.m.id == id) else { return };
        let to = self.noted_to(&self.messages.posts[n]).filter(|_| !self.messages.posts[n].m.noted);
        let p = &mut self.messages.posts[n];
        p.m.noted = true;
        if !p.read {
            let _ = message::save(&p.repo, &p.m);
        }
        let p = &self.messages.posts[n];
        let Some(i) = to.filter(|&i| self.refuses_messages(i, Instant::now()).is_none()) else {
            return;
        };
        let text = note.text(&untrusted::line(&self.shown_name(&p.repo, &p.m.to)), id);
        self.store_note(i, id, &text);
    }

    /// Stores a note about message `id` for ticket `i`'s session.
    fn store_note(&mut self, i: usize, id: u64, text: &str) {
        let t = &self.tickets[i].t;
        let (repo, key) = (t.repo.clone(), t.key.clone());
        let last = self.messages.posts.iter().map(|p| p.m.id).max().unwrap_or(0);
        // One that can't be stored is one the agent doesn't get: `taskman status` says as much.
        if let Ok(m) = message::store(&repo, &key, None, Some(id), text, util::now(), last) {
            self.messages.posts.push(Post::new(repo, m));
        }
    }

    /// Message `id` is over, as `line` says to whoever still waits for it.
    fn finish_message(&mut self, id: u64, line: Line) {
        if let Some(n) = self.messages.posts.iter().position(|p| p.m.id == id) {
            let p = &mut self.messages.posts[n];
            message::remove(&p.repo, &p.m);
            // Read, it stays for the note its sender may be due.
            p.read = line.ok;
            self.log_sent();
            if !line.ok
                || self.messages.posts[n].m.noted
                || self.noted_to(&self.messages.posts[n]).is_none()
            {
                self.messages.posts.remove(n);
            }
        }
        if let Some(n) = self.messages.sending.iter().position(|s| s.message == id) {
            let s = self.messages.sending.remove(n);
            add::reply(&s.id, &s.req, &[line]);
        }
    }

    /// Queues post `n`'s wake-up for conversation `thread` of ticket `i`, or rings for it, off the
    /// UI thread.
    fn queue_wake_up(&mut self, i: usize, n: usize, thread: &str) {
        let t = &self.tickets[i].t;
        let post = &mut self.messages.posts[n];
        let id = post.m.id;
        post.queueing = Some(thread.to_string());
        let what = format!("telling {} of a message", t.display());
        let failed = move |e| Msg::Queued(id, Err(e));
        if let Some(args) = t.cli.queue_args(thread, &message::wake_up(t.cli, id)) {
            let (cli, cwd, queue) = (t.cli, t.cwd.clone(), self.messages.queue.clone());
            let work = move || Msg::Queued(id, queue(cli, &cwd, &args));
            self.reporter().spawn(what, work, failed);
        } else {
            let (status, ring) = (store::status_file(&t.repo, &t.key), self.messages.ring.clone());
            let work = move || Msg::Queued(id, ring(&status, id));
            self.reporter().spawn(what, work, failed);
        }
    }

    /// The CLI took message `id`'s wake-up, or didn't.
    pub(super) fn wake_up_queued(&mut self, id: u64, res: Result<(), String>) {
        let Some(n) = self.messages.posts.iter().position(|p| p.m.id == id) else { return };
        let post = &mut self.messages.posts[n];
        let thread = post.queueing.take();
        let i = self.tickets.iter().position(|tv| post.is_for(&tv.t));
        if let Err(e) = res {
            post.failed += 1;
            let failed = post.failed;
            let later = if failed < TRIES { RETRY } else { RETRY_LATER };
            post.retry_at = Some(Instant::now() + later);
            if failed < TRIES {
                return;
            }
            let to = i.map_or_else(|| post.m.to.clone(), |i| self.tickets[i].t.display().into());
            let to = untrusted::line(&to);
            // Dropped only with its sender there to hear it, as any other was told that it's kept,
            // and only if its session was never told of it, in another conversation say.
            let never_told = post.m.wakes == 0;
            if never_told && self.messages.sending.iter().any(|s| s.message == id) {
                self.finish_message(id, Line::err(format!("{to} wasn't messaged: {e}")));
            } else if failed == TRIES {
                self.warn(format!("{to} couldn't be told of a message, which taskman keeps: {e}"));
            }
            return;
        }
        // Read already: its files are gone, and saving it would bring one back.
        if post.read {
            return;
        }
        post.failed = 0;
        let Some(i) = i else { return };
        let tv = &mut self.tickets[i];
        let running = tv.session.as_ref().is_some_and(|s| !s.exited());
        // A hook's line joins the turn under way, but for one that waits for the user.
        post.busy = running
            && match tv.status.state {
                AgentState::Working => !tv.t.cli.told_by_hook(),
                AgentState::Needs => true,
                _ => false,
            };
        let at = Instant::now();
        post.tell(Told { launch: tv.launch.clone(), down: !running, thread, at });
        // As after a wake (`App::wake_requested`): not put to sleep before it has looked.
        (tv.watch.selected, tv.watch.fresh) = (at, true);
        // Down, it reads its queue once it's up.
        if !running && tv.dormant() {
            self.start_for_message(i);
        }
    }

    /// Answers the sends whose message waits for something that won't come soon, or has waited
    /// as long as the command does.
    fn answer_sends(&mut self, now: Instant) {
        let sending = std::mem::take(&mut self.messages.sending);
        for s in sending {
            match self.send_state(&s, now) {
                Some(line) => add::reply(&s.id, &s.req, &[line]),
                None => self.messages.sending.push(s),
            }
        }
    }

    /// The answer for send `s` at `now`, or None while it waits.
    fn send_state(&self, s: &Sending, now: Instant) -> Option<Line> {
        let id = s.message;
        let Some(p) = self.messages.posts.iter().find(|p| p.m.id == id) else {
            return Some(Line::err(format!("message {id} is gone: its session was closed")));
        };
        let i = self.tickets.iter().position(|tv| p.is_for(&tv.t))?;
        let to = untrusted::line(self.tickets[i].t.display());
        let tv = &self.tickets[i];
        let why = match &p.told {
            Some(_) if tv.status.stopped => self.why_waits(i, Why::Stopped),
            Some(_) => {
                let until = match tv.t.cli.told_by_hook() {
                    true => "it waits for the user, and reads the message after that",
                    false => "it's in a turn, and reads the message when that ends",
                };
                p.busy.then(|| until.to_string())
            }
            None if p.queueing.is_some() => None,
            None => match self.message_step(i, now) {
                Step::Wait(why) => self.why_waits(i, why),
                _ => None,
            },
        };
        let why = why.or_else(|| {
            let late = "its session has been told, or is starting, and hasn't got to it";
            (now >= s.until).then(|| late.to_string())
        })?;
        Some(Line::ok(format!(
            "Message {id} waits for {to}: {why}. It stays there until it's read; don't send it \
             again"
        )))
    }

    /// Ticket `t` closed, and left the list: its messages go with it, read or not. The agents
    /// still due a note about one get it, and the user hears of those unread, as other senders have
    /// no way to.
    pub(super) fn drop_messages(&mut self, t: &Ticket) {
        self.log_sent();
        let due = |p: &&Post| p.is_for(t) && t.agent.is_none() && !p.m.noted;
        let lost: Vec<(usize, u64)> = (self.messages.posts.iter().filter(due))
            .filter_map(|p| Some((self.agent_behind(p)?, p.m.id)))
            .filter(|&(i, _)| self.refuses_messages(i, Instant::now()).is_none())
            .collect();
        for (i, id) in lost {
            self.store_note(i, id, &Note::Closed.text(&untrusted::line(t.display()), id));
        }
        let unread = |p: &&Post| {
            p.is_for(t) && p.m.note.is_none() && message::state(&p.repo, &p.m) == State::Waits
        };
        let unread: Vec<String> =
            self.messages.posts.iter().filter(unread).map(|p| p.m.id.to_string()).collect();
        if !unread.is_empty() {
            let (to, ids) = (untrusted::line(t.display()), unread.join(", "));
            self.warn(format!("{to} was closed with messages it hadn't read: {ids}"));
        }
        self.messages.posts.retain(|p| !p.is_for(t));
        message::remove_all(&t.repo, &t.key);
    }

    /// Agent `old` has the key `new` now, for the messages to it and from it. One that can't be
    /// moved is lost with the old key, which its sender or the user is told.
    pub(super) fn rename_messages(&mut self, old: &Id, new: &str) {
        let to_old = |p: &&Post| !p.read && p.repo == old.0 && p.m.to == old.1;
        let read = |p: &&Post| to_old(p) && message::state(&p.repo, &p.m) == State::Read;
        // Read since the last pass: settled where its mark is.
        let read: Vec<u64> = self.messages.posts.iter().filter(read).map(|p| p.m.id).collect();
        for id in read {
            let to = untrusted::line(&self.shown_name(&old.0, new));
            self.finish_message(id, Line::ok(format!("{to} has read message {id}")));
        }
        let mut lost = Vec::new();
        for p in self.messages.posts.iter_mut().filter(|p| p.repo == old.0) {
            if p.m.from.as_ref() == Some(&old.1) {
                p.m.from = Some(new.into());
                if !p.read {
                    let _ = message::save(&p.repo, &p.m);
                }
            }
            if p.m.to != old.1 {
                continue;
            }
            // Its files went as that was seen.
            if p.read {
                p.m.to = new.into();
                continue;
            }
            match message::rename(&p.repo, &p.m, new) {
                Ok(m) => p.m = m,
                Err(e) => lost.push((p.m.id, e)),
            }
        }
        for (id, e) in lost {
            self.warn(format!("Message {id} was lost as its agent was renamed: {e}"));
            self.finish_message(id, Line::err(format!("message {id} was lost: {e}")));
        }
    }

    /// Answers every send still waiting: taskman is quitting, and keeps their messages.
    pub(super) fn end_sends(&mut self) {
        for s in std::mem::take(&mut self.messages.sending) {
            let line = Line::ok(format!(
                "taskman quit before message {} was read; it's kept, and goes on once taskman \
                 runs again",
                s.message
            ));
            add::reply(&s.id, &s.req, &[line]);
        }
        self.log_sent();
    }
}
