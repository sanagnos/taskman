//! The TUI's state (`App`) and what changes it. This file holds the state and the tick that drives
//! it; the behaviour is split by area into child modules, each with its own `impl App` (a child
//! sees App's private fields, so the split needs no accessors):
//!
//! - `ticket`: one ticket or agent as the TUI holds it (`TicketView`)
//! - `poll`: each session's state, from its hooks' status file and from its screen
//! - `sync`: background fetches and worktree creation, and the messages they send back (`Msg`)
//! - `sessions`: starting sessions, their names, handing them to another terminal and back
//! - `sleep`: putting sessions nobody has looked at for a while to sleep, and waking them
//! - `limit`: the limit the user sets on each CLI's usage: its unit, and whose rows Settings has
//! - `launch`: how a session's CLI starts: its arguments, environment and brief
//! - `input`: keys, the prefix commands, paste; `mouse`: the wheel, selecting, the clipboard
//! - `forms`: fields and form keys; the forms are `add_form`, `settings`, `projects`, `accounts`
//! - `tickets`: adding, closing and renaming tickets and agents, and stacking
//! - `fork`: forking a session into a new agent with a copy of its conversation
//! - `inbox`: the TUI's side of `taskman add` and `taskman close`
//! - `welcome`: the welcome screen's Enter, which starts a session in the home folder
//! - `test_support`: an `App` with nothing read or started, for tests; `events`, the tests that
//!   drive it through its keys, mouse and messages
//!
//! Tokens and tracker clients are `tracker::Clients`; drawing is `ui.rs`.

use crate::background;
use crate::selection::{self, Panel, Selection};
use crate::service::detach::Step;
use crate::store::{self, Config, Project, Saved, Ticket, UiPrefs};
use crate::tracker::{self, Access};
use crate::ui::{self, Areas};
use crate::{add, github, links, resume, spend, theme, update, worktree};
use launch::link_bin;
use poll::take_leftover_status;
use ratatui::layout::{Position, Rect};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use sync::{Msg, STALE};
use tickets::ClosedCreating;
pub use toasts::{Level, Toast};

mod accounts;
pub mod add_form;
mod answer;
pub mod ask;
// Linux only, as sandboxed sessions are (`clone::folder`).
#[cfg(target_os = "linux")]
mod clones;
mod decisions;
#[cfg(test)]
mod events;
mod feed;
mod find;
mod folders;
mod fork;
mod forms;
pub(crate) mod help;
pub mod hold;
mod inbox;
mod input;
mod launch;
mod limit;
mod line_edit;
mod messages;
mod mouse;
#[cfg(target_os = "linux")]
mod offer;
mod poll;
#[cfg(target_os = "linux")]
mod preflight;
mod project_ask;
mod projects;
mod queue;
mod reorder;
mod sessions;
mod settings;
mod sleep;
pub(crate) mod switch;
mod sync;
#[cfg(test)]
pub(crate) mod test_support;
mod ticket;
mod tickets;
pub mod tiles;
pub mod toasts;
mod turns;
mod wake;
pub mod welcome;

pub use forms::{Field, Form, FormKind, List};
pub use launch::{Gone, NESTED_ENV, launch_id};
pub use poll::{AgentState, Status};
pub(crate) use project_ask::GIT_LIMIT as LOOK_LIMIT;
pub use project_ask::{ProjectAsk, check_project, check_project_name, check_role};
pub(crate) use projects::{expand_tilde, look_within};
pub use reorder::Piece;
pub use settings::{Settings, SettingsItem};
pub use sync::Remote;
pub use ticket::{Away, Blocked, Fetch, New, TicketView};

/// Stops a Claude background session by its id.
type Stopper = dyn Fn(&str) -> Result<(), String> + Send + Sync;

/// Asks the installed CLI what it can do for a fork.
type ForkProber =
    dyn Fn(crate::store::Cli) -> Result<crate::coding_cli::ForkProbe, String> + Send + Sync;

/// Shows a notification with the setting's ways, returning whether it's left to the terminal.
type Notifier = dyn Fn(crate::notify::Setting, &str) -> bool + Send + Sync;

/// How often the status files are read and the inbox is checked. Idle, the event loop wakes for
/// nothing else (`App::tick_in`).
const STATUS_EVERY: Duration = Duration::from_millis(300);

/// How long until something done `every` so long, last at `last`, is due again: at once if never.
fn due_in(last: Option<Instant>, every: Duration) -> Duration {
    last.map_or(Duration::ZERO, |t| every.saturating_sub(t.elapsed()))
}

/// How far Help is scrolled; `max` and `page` come from the last frame drawn, 0 when it fits.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct HelpView {
    pub top: u16,
    pub max: u16,
    pub page: u16,
}

pub enum Mode {
    Normal,
    Help(HelpView),
    Form(Box<Form>),
    Settings(Box<Settings>),
    ConfirmClose,
    ConfirmDeleteProject(usize),
    ConfirmDeleteAccount(usize),
    ConfirmQuit,
    /// `prefix R` on a session that's working or needs the user, which restarting interrupts.
    ConfirmRestart(Id),
    /// `prefix t` on such a session: handing it off interrupts it too.
    ConfirmHandOff(Id),
    /// `prefix S`: restart a session sandboxed, or normally.
    ConfirmSwitch(Box<switch::SwitchAsk>),
    /// A `taskman add` that adds a project agent, sets an agent's role or, from a session, creates
    /// a ticket, waiting for the user.
    ConfirmAgent(Box<AgentAsk>),
    /// A session just handed off, inside tmux: open `taskman resume` in a new window?
    OfferTmux(Id),
    /// The ticket's and the session's links (`prefix l`), the selected one highlighted.
    Links(Box<LinkList>),
    /// The find box (`prefix /`): the sidebar narrows to what's typed, or, while it's folded, a
    /// picker over the screen lists the matches.
    Find(find::Find),
    /// The waiting-on-you queue (`prefix w`).
    Queue(queue::Queue),
    /// The needs-you view (`prefix W`): the sessions waiting on the user in the sidebar, one of
    /// them in the pane taking the keys.
    Answer(Box<answer::Answer>),
    /// Moving the selected card, or its project, in the sidebar (`prefix {` and `}`).
    Move(Box<reorder::Moving>),
    /// Every toast shown (`prefix ~`), newest first.
    Log(Scroll),
    /// Sandbox just turned on for a project, or chosen for a session of one: make the entries
    /// Claude Code's folder lacks, so each sandboxed start covers them (`sandbox::offer`)?
    #[cfg(target_os = "linux")]
    OfferConfig(Box<ConfigOffer>),
    /// What a session's turns did (`prefix d`), newest first.
    Turns(Box<turns::Turns>),
}

/// The offer made as Sandbox is turned on for project `repo` (`App::offer_config`), or as a session
/// is chosen sandboxed there with the setting off (`App::offer_first`): the known entries absent
/// from Claude Code's folder `cfg`, and the links it holds that aren't kept as the user's, by name
/// and what each says. Only a yes makes or keeps any; with links, that's a key of its own (`y`).
#[cfg(target_os = "linux")]
pub struct ConfigOffer {
    pub repo: PathBuf,
    pub cfg: PathBuf,
    pub absent: Vec<&'static str>,
    pub links: Vec<(std::ffi::OsString, PathBuf)>,
    /// Made for a session, not from the project's settings, which show again after it.
    pub first: bool,
    /// Keeps an Enter held or typed ahead on the form that opened it from making anything unseen.
    pub guard: ask::Guard,
    /// The list, scrolled when it doesn't fit between the question and the keys.
    pub view: Scroll,
    pub seen: ask::Seen,
}

#[cfg(target_os = "linux")]
impl ConfigOffer {
    /// Whether some of an offer of links hasn't been on screen: one may be a session's, so they're
    /// kept only once all have.
    pub fn unseen(&self) -> bool {
        !self.links.is_empty() && !self.seen.all()
    }

    /// `Seen::show_next`.
    fn show_unseen(&mut self) -> bool {
        self.seen.show_next(&mut self.view)
    }
}

pub struct LinkList {
    pub links: Vec<links::Link>,
    pub sel: usize,
    /// How many of the links, at the top, are the ticket's panels' rather than the session's.
    pub panel: usize,
    /// The list row at the top of the view, moved as it's drawn to keep `sel` in view.
    pub top: usize,
}

/// A request waiting for its dialog (`App::asking`).
struct Asking {
    /// Its inbox id.
    id: String,
    req: add::Request,
    /// `AgentAsk::closed`.
    closed: bool,
    /// For a project, its folder as looked at when the request came: the dialog opens by it, and
    /// an approval looks again.
    folder: Option<projects::Looked>,
}

/// An agent `taskman add` asked for, a ticket a session's `taskman add --new` asked to create, or a
/// project `taskman project add` asked for, or a decision for the message board. A session can run
/// these without a prompt, and text it read (an issue, a PR comment) can tell it to, so an agent,
/// which starts at once with its role in its system prompt, waits for the user; so does a project,
/// in whose folder sessions then work, a new ticket, whose title and description go to the tracker
/// under the user's account and can carry anything the session can read, and a decision, which the
/// other sessions go by. See `take_inbox`.
pub struct AgentAsk {
    /// The request's inbox id: a ticket to create is answered once the user has.
    pub id: String,
    pub req: add::Request,
    /// Whether the agent is open already, so the request only changes its role.
    pub open: bool,
    /// Keeps typing meant for a session, an Enter above all, from answering a dialog that just
    /// appeared.
    pub guard: ask::Guard,
    /// Whether the request was queued while taskman was closed: decided as it was taken, since by
    /// the time the user answers, the command has usually stopped waiting either way.
    pub closed: bool,
    /// The project to add, as the dialog shows it, which is what an approval adds.
    pub project: Option<ProjectAsk>,
    /// How far the body (a role, or a new ticket's title and description) is scrolled, when the
    /// dialog doesn't fit it.
    pub view: Scroll,
    /// How much of the body has been on screen: Enter approves nothing until all of it has.
    pub seen: ask::Seen,
}

/// A view scrolled by `top` rows: the notices, an approval dialog's body, and a form taller than
/// its pane.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scroll {
    pub top: usize,
    /// The most `top` can be, and how many rows a page is, as last drawn.
    pub max: usize,
    pub page: usize,
}

impl Scroll {
    /// Scrolls for `code`; false when it isn't a key that scrolls, or nothing is hidden.
    pub fn key(&mut self, code: crossterm::event::KeyCode) -> bool {
        use crossterm::event::KeyCode;
        let top = match code {
            _ if self.max == 0 => return false,
            KeyCode::Up | KeyCode::Char('k') => self.top.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.top + 1,
            KeyCode::PageUp => self.top.saturating_sub(self.page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.top + self.page,
            KeyCode::Home => 0,
            KeyCode::End => self.max,
            _ => return false,
        };
        self.top = top.min(self.max);
        true
    }
}

/// The quit dialog's detach steps, run on their thread (`service::detach::step`), each reporting
/// back what `detach_reply` says of it.
fn detach_key(tx: &sync::Sender) -> Arc<dyn Fn(Step) + Send + Sync> {
    let tx = tx.clone();
    Arc::new(move |step| {
        let tx = tx.clone();
        let done = move |ok: bool| {
            if let Some(msg) = detach_reply(step, ok) {
                let _ = tx.send(msg);
            }
        };
        crate::service::detach::step(step, Box::new(done));
    })
}

/// What a detach step that did (`ok`) or didn't do what it's for says: only a detach that
/// detached nobody, which says how to detach instead.
fn detach_reply(step: Step, ok: bool) -> Option<Msg> {
    (step == Step::Detach && !ok)
        .then(|| Msg::Toast(Level::Warn, "Couldn't detach: press tmux's prefix, then d".into()))
}

/// How long the keyboard must be quiet before a dialog that opened by itself takes an answer
/// (`ask::Guard`; `ask::RUN_ARMS` for the next in a run).
pub const ASK_ARMS: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Ticket(usize),
    Project(usize),
}

/// A ticket or agent, by its project's main checkout and its key: a key alone can repeat across
/// projects (see `Ticket::is`).
pub type Id = (PathBuf, String);

pub struct App {
    pub tickets: Vec<TicketView>,
    pub sel: usize,
    pub prefs: UiPrefs,
    /// The fields at the top of tickets.json this build doesn't know, saved back as they were.
    unknown: store::Extra,
    pub prefix: bool,
    pub mode: Mode,
    pub projects: Vec<Project>,
    /// Sandboxed sessions' clones, as saved (`clone::Record`): written by this thread alone.
    pub clones: Vec<crate::clone::Record>,
    /// Clone records it can't use, kept as they were and written back unchanged
    /// (`clone::Held`): their folders guarded, their tickets' clones left alone.
    pub held: Vec<crate::clone::Held>,
    /// Branches with what sandboxed sessions committed that the user hasn't said yes to, as saved
    /// (`store::Worked`): a normal ticket on one is held (`clone_worked`, `looked`).
    pub worked: Vec<store::Worked>,
    pub config: Config,
    /// The accounts' tokens, the tracker clients built from them, and Local files boards' listings.
    trackers: tracker::Clients,
    /// Something on screen changed: draw a frame. Not for a session's output, which each session
    /// keeps (`Session::fresh`), so that only the selected one's draws.
    pub dirty: Arc<AtomicBool>,
    /// Given to each session started, to wake the event loop with its output; `tx` has it too.
    wake: crate::session::Wake,
    pub areas: Areas,
    /// The cards and project headers drawn, at the rows they're drawn on, for clicks.
    pub sidebar_hits: Vec<(Rect, Hit)>,
    /// How far the sidebar's list is scrolled; see `ui::sidebar::draw_sidebar`.
    pub sidebar_scroll: ui::SidebarScroll,
    /// Where the Tiles layout is zoomed, and its cursor (`tiles.rs`).
    pub tiles: tiles::Tiles,
    /// The welcome screen's Enter: which CLI it starts, and whether one pressed now counts.
    pub welcome: welcome::Welcome,
    /// The tracker and PR panels' lines, kept between frames.
    pub panel_lines: ui::PanelLines,
    /// A press in the sidebar that may become a drag to reorder it; see `reorder.rs`.
    pub drag: Option<reorder::Drag>,
    /// The project whose header was last clicked or dragged, until a card is selected; see
    /// `current_project`. Its folder, so a reorder or a removal can't point it at another one.
    pub header_project: Option<PathBuf>,
    pub toast: Option<Toast>,
    /// Every toast shown, newest first, up to `toasts::LOG_CAP`; see `prefix ~`.
    pub toast_log: toasts::Log,
    /// Every reading of the accounts' usage limits the poll has read, merged window by window
    /// into one fact per window for each CLI (`poll_status`), which the footer shows.
    pub limits: crate::limits::Facts,
    /// Each sandboxed session's last reading of the limits, by its clone's record: shown in the
    /// footer, never gone by, as the session writes them (`usage_line`).
    pub sandboxed_limits: std::collections::BTreeMap<String, crate::limits::Reading>,
    /// The toolchain folders each project's last sandboxed start left out of its cage, with why
    /// (`sandbox::Policy::left_out`), by the project's folder: its Sandbox row says them.
    pub left_out: std::collections::BTreeMap<PathBuf, Vec<(PathBuf, String)>>,
    /// The known entries of Claude Code's folder that weren't there when each project's offer was
    /// answered (`sandbox::offer::absent`), by the project's folder. Its Sandbox row says them,
    /// with those its running sessions started without (`TicketView::config_absent`), as they
    /// rest on Claude Code's rules alone (`App::config_absent`).
    pub offer_absent: std::collections::BTreeMap<PathBuf, Vec<String>>,
    /// What Claude sessions cost, from every session's record the poll has read and the ledger
    /// saved at earlier runs (`spend::Total`): the footer shows it against a cap, where one is
    /// set and the login reports no limits (`estimate`).
    pub spend: crate::spend::Total,
    /// A listed session's record has shown what a response cost (`spend::Ledger::rose`), in this
    /// run: with no limits reported, its login counts in dollars (`limit_unit`). Kept for the
    /// run whatever becomes of the session, as `limits` is, and found again from the listed
    /// sessions' records at the next: the saved ledger would say it of sessions long closed.
    pub cost_seen: bool,
    /// The CLIs whose usage was at the limit the user set when last looked (`limit_tick`), each
    /// with when it got there: their sessions stop once their turns end, work under way an hour
    /// after that at most (`sleep::WIND_DOWN`), and none starts unasked (`held`).
    pub(crate) limited: Vec<(store::Cli, Instant)>,
    /// A notice that waits for the footer to be free, where a toast raised now would be
    /// replaced by the next or dropped under an error: shown once nothing else is, and then
    /// until a key (`expire_toast`).
    pub(crate) unsaid: Option<String>,
    pub quit: bool,
    /// A file to open in the user's editor; the event loop hands it the terminal meanwhile.
    pub edit: Option<PathBuf>,
    /// Ring the terminal bell on the next frame (a background ticket needs you).
    pub bell: bool,
    /// OSC 52 clipboard writes to forward to the real terminal, of which the last is forwarded
    /// (`clipboard_to_forward`): the selected session's (`take_clipboards`) and taskman's own
    /// copies (`Msg::Copied`).
    pub clipboard_out: Vec<crate::session::Outgoing>,
    /// The session marked as the selected one for its clipboard writes (`sync_clipboard_owner`).
    clipboard_owner: Option<crate::session::Selected>,
    /// Notifications left to the terminal (`notify::escape`), to write on the next frame.
    pub notify_out: Vec<String>,
    /// The last write to an events file failed, and was warned of (`note_events`).
    events_failed: bool,
    /// An events file couldn't be moved aside since the last that could, and that was warned of.
    events_unrotated: bool,
    /// Whether the terminal has the focus, as it last said (focus reports); None until it does.
    pub focused: Option<bool>,
    /// Whether taskman runs in tmux, which answers the colour queries with the attached client's
    /// terminal's: so they're asked again when a client may have attached (`maybe_attached`).
    pub in_tmux: bool,
    /// Whether this is the background service's taskman (`crate::is_service_pane`), in the
    /// service's tmux (`service::detach::available`): its quit dialog can detach the terminal
    /// that pressed `d` instead.
    pub in_service: bool,
    /// Whether `d` is bound in the service's tmux for the quit dialog (`keep_detach_key`).
    detach_armed: bool,
    /// Runs a step of the quit dialog's detach key (`service::detach::step`, on a thread of its
    /// own), warning when a detach fails; tests swap it so they never reach a tmux, and record
    /// the steps.
    pub(crate) detach_key: Arc<dyn Fn(crate::service::detach::Step) + Send + Sync>,
    /// Asking again since a client may have attached (`theme::Again`).
    asking_again: Option<theme::Again>,
    /// The colour replies being picked out of the input (`take_input`).
    catch: theme::Catch,
    /// The colours taken in the read so far, applied at its end (`end_input`).
    replied: theme::Replies,
    /// Ask the terminal for its colours on the next pass (`theme::QUERY_AGAIN`).
    pub ask_colours: bool,
    /// Shows a notification (`notify::send`, run on a thread), returning whether it's left to the
    /// terminal; tests swap it so they never reach the desktop, and record what would have.
    notifier: Arc<Notifier>,
    /// Puts text on the clipboard (`selection::copy`, run on a thread); tests swap it so they
    /// never touch the user's clipboard.
    clipboard: Arc<dyn Fn(&str) -> selection::Copied + Send + Sync>,
    /// Stops a Claude background session by its id (`background::stop`, run on a thread); tests
    /// swap it so they never touch the user's real ones.
    stop_background: Arc<Stopper>,
    /// Asks the installed CLI what it can do for a fork (`Cli::probe_fork`, run on a thread);
    /// tests swap it so they never run the CLIs.
    probe_fork: Arc<ForkProber>,
    /// The last question for a CLI's version, for a session's start (`App::version_wait`): each
    /// has its id.
    version_asks: u64,
    /// Opens a URL in the user's browser (`util::open_url`); tests swap it so they never open
    /// one, and record what would have.
    open_url: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// A drag-selection of rendered text in the Claude, Jira or GitHub pane.
    pub selection: Option<Selection>,
    /// The last left click: where, when, and how many in a row (see `mouse::click_count`).
    pub(crate) last_click: Option<(Position, Instant, u8)>,
    /// The panel holding the selection, rendered whole; set as the panel is drawn.
    pub panel: Option<Panel>,
    /// The running binary, which the sessions' hooks run (`Cli::hooks`).
    exe: PathBuf,
    /// Holds a `taskman` link to the running binary, put first on the sessions' PATH.
    bin_dir: Option<PathBuf>,
    tx: sync::Sender,
    rx: mpsc::Receiver<Msg>,
    /// Unit tests: the threads that report back (`sync::Reporter`) panic before their work, as a
    /// bug in it would.
    #[cfg(test)]
    pub(super) panics: bool,
    last_status_poll: Instant,
    /// When `inbox/alive` was last written, which `take_inbox` does at most once a second.
    heartbeat_at: Option<Instant>,
    /// The Add form's project's worktrees, listed once so typing a key doesn't run git.
    form_worktrees: std::cell::RefCell<Option<(PathBuf, github::Worktrees)>>,
    /// Each project's open issues for the Add form, by folder, with when they were asked for.
    open_issues: std::collections::HashMap<PathBuf, (Instant, add_form::OpenIssues)>,
    /// The accounts gh is logged into, by host, for a project's GitHub account picker, with when
    /// they were asked for; None while gh lists them.
    gh_accounts: std::collections::HashMap<String, projects::GhAccounts>,
    /// The last read of a project's own GitHub account's token for a session's start
    /// (`App::gh_token_wait`): each has its id.
    gh_reads: u64,
    /// Each project's default branch, read from git once.
    default_branches:
        std::cell::RefCell<std::collections::HashMap<PathBuf, crate::worktree::DefaultBranch>>,
    /// Whether each project's folder can show PRs (`github::probe`), by folder: as saved last
    /// time until the check at start answers, and missing for a folder not checked yet.
    github: std::collections::BTreeMap<PathBuf, github::Gh>,
    /// Folders whose last check gh didn't answer (`Gh::Unanswered`) while they kept an earlier
    /// answer in `github`, for Settings to say so; only where the answer is about GitHub.
    gh_unanswered: std::collections::BTreeSet<PathBuf>,
    /// Each folder's latest check of whether it can show PRs (`check_github`).
    gh_checks: std::collections::HashMap<PathBuf, sync::GhCheck>,
    /// While the close dialog is open: whether the ticket's worktree can be removed with it.
    pub close_check: Option<worktree::RemoveCheck>,
    /// While the close dialog is open: why the ticket's worktree couldn't be checked (git failed),
    /// so the dialog offers nothing and says so; the worktree stays.
    pub close_unchecked: Option<String>,
    /// The CLI of the chat the agent in the close dialog leaves to resume, if it has one: looked
    /// up as the dialog opens.
    pub close_chat: Option<store::Cli>,
    /// While the close dialog waits for its worktree check (`confirm_close`): the check's id and
    /// the ticket it's for. Its answer counts only while both still match.
    pub close_checking: Option<(u64, Id)>,
    /// Agents and new tickets `taskman add` asked for, and projects, oldest first, each waiting
    /// for its dialog.
    asking: std::collections::VecDeque<Asking>,
    /// The sessions whose requests are refused for now, and since when: the user declined all of
    /// them (`decline_all`).
    refusing: Vec<(ask::Asker, Instant)>,
    /// The sessions with text typed into them since their last Enter.
    typed_in: std::collections::HashSet<Id>,
    /// Whose request the user declined last.
    declined: Option<ask::Asker>,
    /// When the user answered a dialog with another waiting, until that opens or a key comes.
    answered: Option<Instant>,
    /// The line being typed into a session, until an Enter ends it.
    line: Option<ask::Line>,
    /// Looks at the folders `taskman project add` requests name (`project_ask`).
    looks: project_ask::Looks,
    /// The threads writing to message boards, each waiting for the one before (`on_board`); a quit
    /// waits for them (`end_asks`).
    posting: Vec<std::thread::JoinHandle<()>>,
    /// `taskman close` requests whose PRs were looked up, by inbox id, waiting until nothing
    /// refers to a ticket by its place in the list (`close_next`).
    closing: std::collections::VecDeque<(String, add::Request)>,
    /// `taskman wake` requests whose sessions are starting, one per ticket, until answered
    /// (`answer_wakes`).
    waking: Vec<wake::Waking>,
    /// The messages `taskman send` left, until they're read.
    messages: messages::Messages,
    /// Worktree removals still running, with the names of their tickets: quitting waits for them
    /// (`may_quit`).
    removing: Vec<(Vec<String>, std::thread::JoinHandle<()>)>,
    /// The CLIs of closed tickets still being reaped, by ticket (`keep_reaper`): a ticket added
    /// again takes its own back, so its new session waits for the old CLI as a restart does, and
    /// quitting waits for them all (`stop_sessions`).
    reapers: Vec<(Id, crate::session::Reaper)>,
    /// Tickets closed while git was still creating their worktree, by creation id, until git is
    /// done (`created_after_close`); quitting waits for them (`may_quit`).
    closed_creating: std::collections::HashMap<u64, ClosedCreating>,
    /// The creation each clone being made is for, by record id: a worker's reply for another
    /// isn't its (`clones::Reply`).
    #[cfg(target_os = "linux")]
    clone_creations: std::collections::HashMap<String, u64>,
    /// Records not yet recovered since the start (`recover_clones`), by id: None while their
    /// folder is being looked at, else how long and why they're left alone ("this run: …",
    /// "until its step finishes: …"). Their tickets' clones aren't made, and the tickets don't
    /// close.
    #[cfg(target_os = "linux")]
    recovering: std::collections::HashMap<String, Option<String>>,
    /// Records whose branch is being imported (`import_wanted`), by id: one import each at a time.
    #[cfg(target_os = "linux")]
    fetching: std::collections::HashSet<String>,
    /// Where each sandboxed ticket's record's imports stand, by id (`clones::Imports`).
    #[cfg(target_os = "linux")]
    imports: std::collections::HashMap<String, clones::Imports>,
    /// The first wait before an import that came to nothing lasting is tried again; each next
    /// try waits twice as long, up to `clones::RETRY_MOST`. A test's own.
    #[cfg(target_os = "linux")]
    import_retry: Duration,
    /// When kept records' folders were last looked at again (`clones::KEPT_LOOK`).
    #[cfg(target_os = "linux")]
    kept_looked: Option<Instant>,
    /// Each sandboxed project's repository's common folder, resolved, as its clones' creations
    /// found it: a branch is one clone's across the checkouts of one repository. A hint, which
    /// only widens that check: one gone stale refuses a branch it needn't, never takes one.
    commons: std::collections::HashMap<PathBuf, PathBuf>,
    /// The last worktree creation's id (`create_worktree`).
    creations: u64,
    /// The last sandboxed start's preflight's number (`preflight::Pending`).
    #[cfg(target_os = "linux")]
    preflights: u64,
    /// Runs a sandboxed start's preflight (`sandbox::preflight::check`, on a thread); a test's
    /// answers without the machine.
    #[cfg(target_os = "linux")]
    preflight: Arc<preflight::Preflighter>,
    /// How long a preflight may take before its start is refused (`preflight::LIMIT`); a test's
    /// is shorter.
    #[cfg(target_os = "linux")]
    preflight_limit: std::time::Duration,
    /// Each command a session was spawned with, in order: a test's view of what started.
    #[cfg(test)]
    spawned: Vec<portable_pty::CommandBuilder>,
    /// Checks again, as a sandboxed session starts, what its preflight checked by path
    /// (`sandbox::preflight::at_launch`); a test's answers in place of the disk.
    #[cfg(target_os = "linux")]
    at_launch: Arc<preflight::AtLaunch>,
    /// The last tracker or PR fetch's id (`Remote::start`), or open issues list's
    /// (`add_form::Listing`), which its reply carries so a late one is told from the latest.
    fetches: u64,
    pub updater: update::Updater,
    /// Why tickets.json and config.json couldn't be saved last time, if they couldn't.
    save_errors: [Option<String>; 2],
    /// The ledger of what sessions cost has changed since it was last saved, or the last save
    /// failed (`save_spend_due`).
    spend_unsaved: bool,
    /// When a save of that ledger was last tried.
    spend_tried: Option<Instant>,
    /// The last try failed and said so: a failure is said once, not at every try.
    spend_failing: bool,
    /// Closed tickets' records of what they cost, to remove once the ledger that has them is
    /// saved: till then they're the only copy on disk.
    spend_kept: Vec<PathBuf>,
    /// The last form check's id.
    checks: u64,
    /// The folders being read for the new project form (`App::list_folders`). The App's rather
    /// than the form's, so opening the form again doesn't start more beside those that hang.
    folder_reads: Vec<folders::Read>,
    /// The OS keychain the account form can save a token to, once found (`Keychain::probe`); None
    /// where there's none, as on WSL or a server, and until the check at start is done.
    pub keychain: Option<crate::keychain::Keychain>,
    /// Whether that check has answered: until it has, the account form offers no File, which on a
    /// machine with a keychain would be the wrong place.
    pub keychain_probed: bool,
    /// What the bug report link fills in about the machine (`help::Machine`), once looked up.
    pub machine: Option<help::Machine>,
    /// Whether that lookup has started: it runs once, when Help & feedback first shows.
    machine_asked: bool,
    /// What the terminal said about its colours at start (`theme::ask`), and the theme drawn
    /// with: from that and `config.theme` (`apply_theme`).
    pub probe: theme::Probe,
    pub theme: theme::Theme,
}

impl App {
    /// `wake` wakes the event loop for the sessions' output and the threads' replies.
    pub fn new(exe: &Path, mut saved: Saved, config: Config, wake: crate::session::Wake) -> Self {
        let resumed = take_leftover_status(
            &mut saved.tickets,
            |t| store::status_file(&t.repo, &t.key),
            store::legacy_status_file,
            // A session running in another terminal still writes its status file.
            |t| {
                matches!(
                    resume::peek(&resume::owner_file(&t.repo, &t.key)),
                    resume::Owner::Outside(_)
                )
            },
            |sid| saved.projects.iter().any(|p| p.closed_chat(sid)),
        );
        let mut app = Self::from_saved(exe, saved, config, update::Updater::new(exe), wake);
        // From here the guard goes by the records in memory, not the file.
        crate::clone::hand_over(&app.guards());
        #[cfg(target_os = "linux")]
        app.recover_clones();
        app.load_spend();
        app.load_messages();
        app.bin_dir = link_bin(exe);
        app.rebuild_clients();
        app.probe_keychain();
        #[cfg(target_os = "linux")]
        app.look_at_config();
        // The first frame draws from the saved answers; gh can take a second to give its own.
        app.check_github(app.projects.iter().map(|p| p.repo.clone()).collect());
        if resumed {
            app.save();
        }
        app
    }

    /// The state alone, with nothing read or started: no tokens, no PR panels, no session.
    fn from_saved(
        exe: &Path,
        mut saved: Saved,
        config: Config,
        updater: update::Updater,
        wake: crate::session::Wake,
    ) -> Self {
        let github = std::mem::take(&mut saved.ui.github);
        let (tx, rx) = sync::Sender::channel(wake.clone());
        let tickets: Vec<TicketView> = saved.tickets.into_iter().map(TicketView::new).collect();
        let sel = saved.selected.min(tickets.len().saturating_sub(1));
        let theme = theme::Theme::new(config.theme, &theme::Probe::default());
        let mut app = Self {
            tickets,
            sel,
            prefs: saved.ui,
            unknown: saved.extra,
            prefix: false,
            mode: Mode::Normal,
            projects: saved.projects,
            clones: saved.clones.ok,
            worked: saved.worked,
            held: saved.clones.held,
            config,
            trackers: Default::default(),
            dirty: Arc::new(AtomicBool::new(true)),
            wake,
            areas: Areas::default(),
            sidebar_hits: Vec::new(),
            sidebar_scroll: ui::SidebarScroll::default(),
            tiles: tiles::Tiles::default(),
            welcome: welcome::Welcome::new(),
            panel_lines: ui::PanelLines::default(),
            drag: None,
            header_project: None,
            toast: None,
            toast_log: Default::default(),
            limits: Default::default(),
            sandboxed_limits: Default::default(),
            left_out: Default::default(),
            offer_absent: Default::default(),
            spend: Default::default(),
            cost_seen: false,
            limited: Vec::new(),
            unsaid: None,
            quit: false,
            edit: None,
            bell: false,
            clipboard_out: Vec::new(),
            clipboard_owner: None,
            notify_out: Vec::new(),
            events_failed: false,
            events_unrotated: false,
            focused: None,
            in_tmux: false,
            in_service: false,
            detach_armed: false,
            detach_key: detach_key(&tx),
            asking_again: None,
            catch: theme::Catch::default(),
            replied: theme::Replies::default(),
            ask_colours: false,
            notifier: Arc::new(crate::notify::send),
            clipboard: Arc::new(selection::copy),
            stop_background: Arc::new(background::stop),
            probe_fork: Arc::new(crate::store::Cli::probe_fork),
            version_asks: 0,
            open_url: Arc::new(crate::util::open_url),
            selection: None,
            last_click: None,
            panel: None,
            exe: exe.to_path_buf(),
            bin_dir: None,
            tx,
            rx,
            #[cfg(test)]
            panics: false,
            last_status_poll: Instant::now().checked_sub(STATUS_EVERY).unwrap_or_else(Instant::now),
            heartbeat_at: None,
            form_worktrees: Default::default(),
            open_issues: Default::default(),
            gh_accounts: Default::default(),
            gh_reads: 0,
            default_branches: Default::default(),
            github,
            gh_unanswered: Default::default(),
            gh_checks: Default::default(),
            close_check: None,
            close_unchecked: None,
            close_chat: None,
            close_checking: None,
            asking: Default::default(),
            refusing: Vec::new(),
            typed_in: std::collections::HashSet::new(),
            declined: None,
            answered: None,
            line: None,
            looks: Default::default(),
            posting: Vec::new(),
            closing: Default::default(),
            waking: Vec::new(),
            messages: Default::default(),
            removing: Vec::new(),
            reapers: Vec::new(),
            closed_creating: Default::default(),
            #[cfg(target_os = "linux")]
            clone_creations: Default::default(),
            #[cfg(target_os = "linux")]
            recovering: Default::default(),
            #[cfg(target_os = "linux")]
            fetching: Default::default(),
            #[cfg(target_os = "linux")]
            imports: Default::default(),
            #[cfg(target_os = "linux")]
            import_retry: clones::RETRY_FIRST,
            #[cfg(target_os = "linux")]
            kept_looked: None,
            commons: Default::default(),
            creations: 0,
            #[cfg(target_os = "linux")]
            preflights: 0,
            #[cfg(target_os = "linux")]
            preflight: Arc::new(crate::sandbox::preflight::check),
            #[cfg(target_os = "linux")]
            preflight_limit: preflight::LIMIT,
            #[cfg(test)]
            spawned: Vec::new(),
            #[cfg(target_os = "linux")]
            at_launch: Arc::new(crate::sandbox::preflight::at_launch),
            fetches: 0,
            updater,
            save_errors: Default::default(),
            spend_unsaved: false,
            spend_tried: None,
            spend_failing: false,
            spend_kept: Vec::new(),
            checks: 0,
            folder_reads: Vec::new(),
            keychain: None,
            keychain_probed: false,
            machine: None,
            machine_asked: false,
            probe: theme::Probe::default(),
            theme,
        };
        // Tiles open on every project, the cursor on the selected session's.
        app.tiles_at_start();
        app
    }

    /// Saves the state; a failure is toasted, and toasted again until a save works. A change
    /// that's hard to undo, or that lets go of a session's claim, uses `try_save` instead.
    fn save(&mut self) {
        let _ = self.try_save();
        self.show_save_error();
    }

    /// Saves the state, for a change that's undone when it can't be saved, and says so itself:
    /// Err with why. `taskman resume` finds sessions in the saved state, so a session's owner lock
    /// goes, and a folder it could run in is deleted, only once the state no longer lists it.
    fn try_save(&mut self) -> Result<(), String> {
        let clones = crate::clone::Records { ok: self.clones.clone(), held: self.held.clone() };
        let saved = Saved {
            projects: self.projects.clone(),
            tickets: self.tickets.iter().map(|tv| tv.t.clone()).collect(),
            selected: self.sel,
            ui: store::UiPrefs {
                github: (self.github.iter())
                    .filter(|(repo, gh)| {
                        gh.saved() && self.projects.iter().any(|p| &p.repo == *repo)
                    })
                    .map(|(repo, gh)| (repo.clone(), *gh))
                    .collect(),
                ..self.prefs.clone()
            },
            format: store::Format::default(),
            clones,
            worked: self.worked.clone(),
            extra: self.unknown.clone(),
        };
        let saved = Saved { format: store::Format::of(&saved), ..saved };
        let path = store::state_dir().join("tickets.json");
        let res = store::save(&saved);
        if res.is_ok() {
            crate::clone::hand_over(&saved.clones.guards());
        }
        self.save_errors[0] = res.as_ref().err().map(|e| unsaved(&path, e));
        res.map_err(|e| format!("couldn't save {}: {e}", store::tilde(&path)))
    }

    fn save_config(&mut self) {
        // `taskman remote login` may have set it since this taskman read the file. Not locked
        // against each other: the window is milliseconds, and the next login saves a lost address
        // again (`remote::address`). With no file, or one that can't be read, nothing newer is
        // known.
        if store::config_path().exists()
            && let Ok(saved) = store::load_config()
        {
            self.config.remote_url = saved.remote_url;
        }
        self.save_errors[1] =
            store::save_config(&self.config).err().map(|e| unsaved(&store::config_path(), &e));
        self.show_save_error();
    }

    /// Reads the ledger of what Claude sessions cost that earlier runs saved (`spend::Total`),
    /// and merges into it the records no ticket owns: one a session wrote as it stopped, after
    /// its ticket's files had gone, or one left where the ledger couldn't be saved. A saved
    /// ledger this build can't read is said once and left as it is. Temporary files that runs
    /// ended part-way through left beside the status files go too.
    pub(crate) fn load_spend(&mut self) {
        self.spend = spend::Total::load();
        if let Some(why) = self.spend.unreadable() {
            self.error(why.to_string());
            // Said: not again at each try.
            self.spend_failing = true;
        }
        crate::status_file::remove_stale_temps(&store::status_dir(), STALE_TEMP);
        // A record a session's status line found wasn't one, and set aside rather than write
        // over: what it held isn't counted, which the user should know, and can clear.
        if let Some(aside) = spend::set_aside(&store::status_dir()).first() {
            self.warn(format!(
                "{} couldn't be read, and what it held isn't counted in the spend estimate; remove it once you've looked",
                store::tilde(aside)
            ));
        }
        let owned = self.spend_records();
        self.keep_spend(spend::strays(&store::status_dir(), &owned));
    }

    /// The records of what the listed tickets' sessions cost: theirs to write.
    fn spend_records(&self) -> std::collections::BTreeSet<PathBuf> {
        let record = |tv: &TicketView| spend::file(&store::status_file(&tv.t.repo, &tv.t.key));
        self.tickets.iter().map(record).collect()
    }

    /// Tries to save the ledger of what Claude sessions cost; Err with why. Once it's saved,
    /// closed tickets' records it holds go, unless a ticket listed again has taken the name.
    /// Each is read again first: a session still stopping when its ticket closed can have
    /// written it since, and nothing else reads a closed ticket's record. What that adds is
    /// saved before the record goes.
    pub(super) fn try_save_spend(&mut self) -> Result<(), String> {
        self.spend_tried = Some(Instant::now());
        let res = self.spend.save(crate::util::now());
        self.spend_unsaved = res.is_err();
        if res.is_ok() {
            self.spend_failing = false;
            let listed = self.spend_records();
            let mut kept = std::mem::take(&mut self.spend_kept);
            kept.retain(|path| !listed.contains(path));
            let mut changed = false;
            for path in &kept {
                if let Some(record) = spend::read(path) {
                    changed |= self.spend.fold(&record);
                }
            }
            if changed && let Err(why) = self.spend.save(crate::util::now()) {
                (self.spend_unsaved, self.spend_kept) = (true, kept);
                return Err(why);
            }
            for path in kept {
                let _ = std::fs::remove_file(path);
            }
        }
        res
    }

    /// Saves the ledger of what Claude sessions cost, saying so when that fails and the try
    /// before didn't: it's tried again each minute (`save_spend_due`), and the sessions' and
    /// closed tickets' records keep what it holds meanwhile.
    fn save_spend(&mut self) {
        if let Err(why) = self.try_save_spend()
            && !std::mem::replace(&mut self.spend_failing, true)
        {
            self.error(format!("{why}; taskman tries again each minute"));
        }
    }

    /// Saves the ledger of what Claude sessions cost when it changed since its last save, at
    /// most each `SPEND_EVERY`, so a session's record isn't the only copy for long: the status
    /// line prunes its record by its own clock, and a record can be lost with its folder.
    pub(super) fn save_spend_due(&mut self) {
        let due = self.spend_tried.is_none_or(|t| t.elapsed() >= SPEND_EVERY);
        if self.spend_unsaved && due {
            self.save_spend();
        }
    }

    /// Merges the session records at `paths` into the ledger and saves it, so what a closed
    /// ticket's sessions cost stays counted when its files go; the records go once it's saved.
    /// A record this build can't read stays where it is, for a taskman that can.
    fn keep_spend(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if let Some(record) = spend::read(&path) {
                self.spend_unsaved |= self.spend.fold(&record);
                self.spend_kept.push(path);
            }
        }
        if self.spend_unsaved {
            self.save_spend();
        } else if !self.spend_kept.is_empty() {
            // The saved ledger has them all already.
            let _ = self.try_save_spend();
        }
    }

    /// Removes a closed ticket's files (`poll::remove_status_files`), what its sessions cost
    /// kept in the saved ledger first.
    pub(super) fn remove_files(&mut self, t: &Ticket) {
        let status = store::status_file(&t.repo, &t.key);
        self.keep_spend(vec![spend::file(&status)]);
        let _ = std::fs::remove_file(spend::aside(&status));
        poll::remove_status_files(t);
        crate::events::forget_place(&t.repo, &t.key);
        self.drop_messages(t);
    }

    /// What sandboxed sessions said they spent in `period`, which no cap counts, as they wrote
    /// it themselves: shown beside the count, marked (`general_form`).
    pub fn sandboxed_spent(&self, period: &spend::Period) -> u64 {
        let mut all = spend::Ledger::default();
        for tv in &self.tickets {
            all.merge(&tv.outbox_spend);
        }
        all.since(period.start)
    }

    /// The month's spend as a share of the cap the user set, at `now`: None with no cap, which
    /// is how it starts, and where the limit isn't in dollars (`limit_unit`), so a cap set on
    /// a login that reports limits shows nothing and stops nothing. For the one CLI that says
    /// what a session cost (`Cli::reports_cost`).
    pub fn estimate(&self, now: i64) -> Option<spend::Estimate> {
        let cli = store::Cli::ALL.into_iter().find(|cli| cli.reports_cost())?;
        if self.limit_unit(cli) != limit::Unit::Dollars {
            return None;
        }
        let cap = self.config.claude_cap()?;
        let period = spend::Period::at(now, self.config.cap_day())?;
        Some(self.spend.estimate(cli, cap, &period))
    }

    /// The footer's usage line at `now`, in `room` columns: each CLI's limits, or for a login
    /// with none and a cap set, the estimate of its spend; a number at the limit the user set
    /// says so (`limits::Facts::line_with`). Not one the limit no longer goes by, a reading with
    /// no reset time past its hour (`limits::Facts::week_held`): the mark would say sessions
    /// are held when none is.
    pub fn usage_line(&self, now: i64, room: usize) -> Option<String> {
        let selected = self.selected().map(|tv| tv.t.cli);
        let estimate = self.estimate(now);
        let limit =
            |cli| self.percent_limit(cli).filter(|_| self.limits.week_held(cli, now).is_some());
        if self.sandboxed_limits.is_empty() {
            return self.limits.line_with(now, room, selected, estimate.as_ref(), &limit);
        }
        // With what sandboxed sessions said, which only the line shows: the limit's mark and
        // `App::at_limit` go by `limits` alone.
        let mut shown = self.limits.clone();
        for reading in self.sandboxed_limits.values() {
            shown.fold(reading, now);
        }
        shown.line_with(now, room, selected, estimate.as_ref(), &limit)
    }

    /// Toasts a failed save, and keeps toasting it until a save works: later toasts would hide a
    /// single one, and changes are being lost meanwhile.
    fn show_save_error(&mut self) {
        let shown =
            self.toast.as_ref().is_some_and(|t| self.save_errors.contains(&Some(t.msg.clone())));
        if !shown && let Some(e) = self.save_errors.iter().flatten().next().cloned() {
            self.error(e);
        }
    }

    /// Reads the tokens not read yet, in the background, and builds the clients projects need
    /// (`tracker::Clients::rebuild`). Runs at startup and whenever accounts or projects change.
    fn rebuild_clients(&mut self) {
        let report = self.reporter();
        self.trackers.rebuild(&self.config, &self.projects, move |a| {
            let what = format!("reading the token of {}", a.label());
            let token = report.reported(&what, || a.resolve_token()).and_then(|t| t);
            report.send(Msg::Token(a.token, token));
        });
    }

    /// Asks, in the background, whether there's an OS keychain to keep tokens in. The Keep in
    /// field waits for the answer (`keychain_probed`), which a panic makes "none".
    fn probe_keychain(&self) {
        self.reporter().spawn(
            "looking for the keychain".into(),
            || {
                let keychain = crate::keychain::Keychain::os();
                Msg::Keychain(keychain.probe().then_some(keychain))
            },
            |_| Msg::Keychain(None),
        );
    }

    /// Every clone record's guard, the held ones' included (`clone::Records::guards`): for
    /// whatever keeps other sessions, worktrees and clones out of a clone's folder.
    pub(crate) fn guards(&self) -> Vec<crate::clone::Record> {
        crate::clone::guards(&self.clones, &self.held)
    }

    /// The folders other open tickets work in (`store::taken`), for ticket `key` of `repo`.
    pub(crate) fn taken(&self, repo: &Path, key: &str) -> Vec<PathBuf> {
        store::taken(self.tickets.iter().map(|tv| &tv.t), repo, key)
    }

    pub fn project_of(&self, t: &Ticket) -> Option<usize> {
        self.projects.iter().position(|p| p.repo == t.repo)
    }

    /// Whether `t`'s session is a sandboxed one: chosen so (`Ticket::sandboxed`), or it has a
    /// clone, which only a sandboxed session works in.
    pub fn sandboxed(&self, t: &Ticket) -> bool {
        t.sandboxed || t.clone_id.is_some()
    }

    /// The issue the ticket's PR closes, when its tracker is the repository's own issues.
    pub fn closes(&self, t: &Ticket) -> Option<crate::github::Closes> {
        self.projects.get(self.project_of(t)?)?.tracker.as_ref()?.closes(&t.key)
    }

    pub fn access(&self, t: &Ticket) -> Access {
        self.trackers.access(&self.config, self.project_of(t).map(|p| &self.projects[p]))
    }

    /// The ticket's page on its tracker.
    pub fn issue_url(&self, t: &Ticket) -> Option<String> {
        self.projects.get(self.project_of(t)?)?.tracker.as_ref()?.issue_url(&t.key)
    }

    /// Ticket indices grouped by project, in project order; `visible_only` skips collapsed groups.
    pub fn ordered(&self, visible_only: bool) -> Vec<usize> {
        let mut out = Vec::new();
        for (p, proj) in self.projects.iter().enumerate() {
            if visible_only && proj.collapsed {
                continue;
            }
            out.extend(self.members(p));
        }
        out
    }

    /// The project's agents, then its tickets, in the order they were added.
    pub fn members(&self, p: usize) -> Vec<usize> {
        let mine: Vec<usize> = (0..self.tickets.len())
            .filter(|&i| self.project_of(&self.tickets[i].t) == Some(p))
            .collect();
        let (agents, tickets): (Vec<usize>, Vec<usize>) =
            mine.into_iter().partition(|&i| self.tickets[i].t.agent.is_some());
        agents.into_iter().chain(tickets).collect()
    }

    /// Quits as Enter on the quit dialog does, and as a signal does: the news of the session shown
    /// counts as seen, the state is saved, and the loop ends once `may_quit` allows.
    pub fn request_quit(&mut self) {
        if self.quit {
            return;
        }
        if let Some(tv) = self.selection_in_sight().and_then(|i| self.tickets.get_mut(i)) {
            tv.mark_seen();
        }
        self.save();
        if self.spend_unsaved {
            self.save_spend();
        }
        self.quit = true;
    }

    /// In the service, binds the quit dialog's detach key in tmux while the dialog is open, and
    /// unbinds it once it's closed, however it closed (`service::detach`). Run after each event
    /// and each pass's messages, the only ways the dialog opens or closes. Not as taskman ends:
    /// the supervisor ends the service's tmux then, and the binding with it.
    pub fn keep_detach_key(&mut self) {
        let open = self.in_service && matches!(self.mode, Mode::ConfirmQuit);
        if open != self.detach_armed {
            self.detach_armed = open;
            let step = if open { Step::Arm } else { Step::Disarm };
            (self.detach_key)(step);
        }
    }

    /// The quit dialog's `d`, in the service: detaches the terminal that pressed it
    /// (`service::detach`), while taskman and its sessions run on for any other terminal attached
    /// and the next `taskman attach`.
    pub(super) fn detach(&mut self) {
        self.mode = Mode::Normal;
        // The detach unbinds the key, after the binding on the same thread.
        self.detach_armed = false;
        (self.detach_key)(Step::Detach);
    }

    /// Stops every session, together (`session::stop_all`), so quitting takes a moment in all
    /// rather than one per session, and waits for the CLIs of sessions stopped earlier that are
    /// still being reaped, so none runs on unattended.
    pub fn stop_sessions(&mut self) {
        self.end_wakes();
        self.end_sends();
        self.end_asks();
        let sessions = self.tickets.iter_mut().filter_map(|tv| tv.session.take()).collect();
        let reapers = self
            .tickets
            .iter_mut()
            .filter_map(TicketView::take_reaper)
            .chain(self.reapers.drain(..).map(|(_, r)| r))
            .collect();
        crate::session::stop_all(sessions, reapers);
    }

    /// Keeps a closed ticket's reaper, if its CLI is still being reaped, until the ticket comes
    /// back (`take_reaper`) or taskman quits.
    pub(crate) fn keep_reaper(&mut self, id: Id, reaper: Option<crate::session::Reaper>) {
        self.reapers.retain(|(_, r)| !r.done());
        if let Some(r) = reaper.filter(|r| !r.done()) {
            self.reapers.push((id, r));
        }
    }

    /// The reaper of a ticket closed a moment ago and added again, for its new `TicketView`.
    fn take_reaper(&mut self, repo: &Path, key: &str) -> Option<crate::session::Reaper> {
        let i = self.reapers.iter().position(|(id, _)| id.0 == repo && id.1 == key)?;
        Some(self.reapers.remove(i).1)
    }

    /// Whether the event loop may end after a quit: only once no worktree removal runs, which
    /// would otherwise stop between deleting the folder and its branch, and never reply, and no git
    /// still creates the worktree of a ticket that closed meanwhile, which would be left behind.
    /// Until then the toast says what it waits for.
    pub fn may_quit(&mut self) -> bool {
        if !self.quit {
            return false;
        }
        self.removing.retain(|(_, removal)| !removal.is_finished());
        // A thread that had ended at the last check sent its message before that tick's drain;
        // still here, it sent none.
        self.closed_creating.retain(|_, c| !c.ended);
        for c in self.closed_creating.values_mut() {
            c.ended = c.thread.as_ref().is_none_or(|t| t.is_finished());
        }
        // A closed ticket's worktree git still creates is removed once git is done.
        let creating = self.closed_creating.values().filter(|c| !c.keep).map(|c| c.key.as_str());
        let names: Vec<&str> =
            self.removing.iter().flat_map(|(n, _)| n).map(String::as_str).chain(creating).collect();
        if names.is_empty() {
            return true;
        }
        let text = quit_waits_for(&names);
        self.toast(text);
        false
    }

    /// The tickets whose worktrees a quit would wait for now (see `may_quit`), for the quit
    /// dialog to name.
    pub fn quit_would_wait_for(&self) -> Vec<&str> {
        let creating = self
            .closed_creating
            .values()
            .filter(|c| !c.keep && c.thread.as_ref().is_some_and(|t| !t.is_finished()));
        let removing = self.removing.iter().filter(|(_, removal)| !removal.is_finished());
        removing
            .flat_map(|(n, _)| n)
            .map(String::as_str)
            .chain(creating.map(|c| c.key.as_str()))
            .collect()
    }

    pub fn selected(&self) -> Option<&TicketView> {
        self.tickets.get(self.sel)
    }

    /// The ticket the screen shows, its session in the pane and its panels beside it: the
    /// selected one, unless the tiles are zoomed out of it, or the session the needs-you view
    /// shows (`answer::Answer::shown`), which leaves the selection as it was. None in a needs-you
    /// view with nothing left to show, and on the tiles. Whatever stands for "the session the
    /// user is looking at" goes by it: what's seen, the bell and notifications, the clipboard and
    /// the frames its output calls for. What stays with the selection behind the needs-you view
    /// goes by `selection_in_sight`.
    pub fn in_view(&self) -> Option<usize> {
        match &self.mode {
            Mode::Answer(q) => q.shown.as_ref().and_then(|(repo, key)| self.find_ticket(repo, key)),
            _ if self.session_hidden() => None,
            _ => (self.sel < self.tickets.len()).then_some(self.sel),
        }
    }

    /// The selection, unless the tiles hide it: the session the user goes back to, which the
    /// needs-you view leaves as it was. Sleep, the seen mark at quit and reading a refreshed
    /// ticket's comments go by it, and stay on the selection behind the view, as `in_view` doesn't.
    pub fn selection_in_sight(&self) -> Option<usize> {
        (!self.session_hidden() && self.sel < self.tickets.len()).then_some(self.sel)
    }

    /// The ticket at `in_view`.
    pub fn viewed(&self) -> Option<&TicketView> {
        self.in_view().map(|i| &self.tickets[i])
    }

    /// A ticket or agent's index, by its project's main checkout and its key.
    pub fn find_ticket(&self, repo: &Path, key: &str) -> Option<usize> {
        self.tickets.iter().position(|tv| tv.t.is(repo, key))
    }

    /// Whether the session on screen has written anything since its pane was last drawn. The
    /// others' output isn't drawn for: the sidebar learns of it from the status poll.
    pub fn selected_fresh(&self) -> bool {
        self.viewed().and_then(|tv| tv.session.as_ref()).is_some_and(crate::session::Session::fresh)
    }

    /// Takes what calls for a frame (`dirty`, the output of the session on screen), as one is
    /// drawn.
    pub fn take_redraw(&self) {
        self.dirty.store(false, Ordering::Relaxed);
        if let Some(s) = self.viewed().and_then(|tv| tv.session.as_ref()) {
            s.drawn();
        }
    }

    /// How long until `tick` has work of its own to do: the next status poll, or the next step of
    /// a drag held at an edge. The event loop waits no longer, since nothing wakes it for these;
    /// the threads' replies (`sync::Sender`) and the sessions' output do wake it.
    pub fn tick_in(&self) -> Duration {
        let again = self.asking_again.as_ref().and_then(|a| a.next_in(Instant::now()));
        [
            self.selection_scrolls_in(),
            self.drag_scrolls_in(),
            again,
            self.answer_arms_in(),
            self.guard_ends_in(),
        ]
        .into_iter()
        .flatten()
        .fold(due_in(Some(self.last_status_poll), STATUS_EVERY), Duration::min)
    }

    pub fn tick(&mut self, screen: Rect) {
        self.lay_out(screen);
        self.follow_selection();
        self.follow_drag();
        self.drain_messages();
        if self.last_status_poll.elapsed() >= STATUS_EVERY {
            self.last_status_poll = Instant::now();
            self.poll_status();
            self.poll_turns();
            self.poll_board();
            self.take_inbox();
        }
        self.ask_next();
        self.close_next();
        self.schedule_fetches();
        self.look_for_remote();
        self.resume_worktrees();
        if self.updater.poll(self.config.auto_update) {
            self.dirty.store(true, Ordering::Relaxed);
        }
        self.welcome_looks();
        self.ensure_selected_session();
        self.sleep_tick(Instant::now());
        self.ask_colours_again(Instant::now());
        self.follow_answer();
        self.follow_guard();
        self.take_clipboards();
        self.mark_in_view_seen();
        self.expire_toast();
    }

    /// What's on screen is seen: the selected ticket, or in the needs-you view the session shown,
    /// not the selected one hidden behind it.
    pub(super) fn mark_in_view_seen(&mut self) {
        if let Some(tv) = self.in_view().map(|i| &mut self.tickets[i]) {
            tv.status.seen = true;
            tv.new = false;
        }
    }

    /// Lays the screen out and fits the session on screen (`in_view`) to its pane, with the
    /// panels its ticket has, so it's the size it has when selected wherever it's shown. From
    /// `tick`, with the terminal's size, and from `ui::draw`, with the frame's: the terminal can
    /// shrink between the two, and the frame's buffer is then the new size while the session's
    /// pane and its links are written into it directly, past its end with the old layout.
    pub fn lay_out(&mut self, screen: Rect) {
        let areas = self.layout_at(screen);
        if areas != self.areas {
            // A selection is held in screen cells, which now show something else.
            self.selection = None;
            self.areas = areas;
        }
        let shown = self.laid_out();
        if let Some(s) = shown.and_then(|i| self.tickets[i].session.as_mut()) {
            s.resize(areas.claude.height, areas.claude.width);
        }
    }

    /// The session whose pane is laid out: the one on screen (`in_view`), or, while the tiles
    /// hide the selection, the selection, unseen, at the size it shows at once opened: zooming in
    /// and out never resizes it.
    pub fn laid_out(&self) -> Option<usize> {
        match self.in_view() {
            None if self.session_hidden() => (self.sel < self.tickets.len()).then_some(self.sel),
            shown => shown,
        }
    }

    /// The screen `screen` laid out in the layout in use (`ui::layout`, `ui::tiles_layout`). Zoomed
    /// out of a session, the Tiles layout still lays the session's pane out, unseen, so a session
    /// that starts meanwhile starts at the size it's shown at.
    pub fn layout_at(&self, screen: Rect) -> Areas {
        match self.zoom() {
            None => ui::layout(screen, &self.prefs, self.panels()),
            Some(zoom) => ui::tiles_layout(screen, self.panels(), zoom != tiles::Zoom::Session),
        }
    }

    /// Which of the tracker and PR panels show beside the session on screen: only what its
    /// project has connected, and only what `j` and `g` leave on. An agent's board takes the
    /// column once its project has a tracker or tickets.
    pub fn panels(&self) -> (bool, bool) {
        let Some(tv) = self.laid_out().map(|i| &self.tickets[i]) else { return (false, false) };
        let tracker = self.project_of(&tv.t).is_some_and(|p| self.projects[p].tracker.is_some());
        if tv.t.agent.is_some() {
            let board = self.agent_board(tv);
            return (board && self.prefs.show_jira, board && self.prefs.show_gh);
        }
        (
            tracker && self.prefs.show_jira,
            self.github.get(&tv.t.repo) == Some(&github::Gh::Ready) && self.prefs.show_gh,
        )
    }

    /// Whether agent `tv`'s project has a board to show in its panels' place: a tracker, or
    /// tickets.
    pub fn agent_board(&self, tv: &TicketView) -> bool {
        let tracker = self.project_of(&tv.t).is_some_and(|p| self.projects[p].tracker.is_some());
        tracker || self.tickets.iter().any(|x| x.t.repo == tv.t.repo && x.t.agent.is_none())
    }

    /// Selects ticket `i`: by key, number or click, so the sidebar shows its card even when it's
    /// selected already and the wheel had scrolled it out of view, or its project folded. Every
    /// caller is the user going to the ticket, so unfolding never undoes a fold they didn't see;
    /// on the tiles they see no folds, so the sidebar's stay as they were.
    pub fn select(&mut self, i: usize) {
        if i >= self.tickets.len() {
            return;
        }
        self.header_project = None;
        self.sidebar_scroll.asked = true;
        let folded = (self.project_of(&self.tickets[i].t))
            .filter(|&p| self.projects[p].collapsed && !self.tiled());
        if let Some(p) = folded {
            self.projects[p].collapsed = false;
        }
        if i != self.sel {
            self.selection = None;
            // What came while the tiles hid it is still news.
            let was_shown = self.shown(self.sel);
            if let Some(prev) = self.tickets.get_mut(self.sel) {
                if was_shown {
                    prev.leave();
                } else {
                    prev.clear_fresh();
                }
            }
            self.sel = i;
            let tv = &mut self.tickets[i];
            tv.status.seen = true;
            tv.new = false;
            // Read once it's in front of the user, whatever its panels show; a refresh that
            // lands while it stays selected is read too (`mark_selected`).
            tv.mark_seen();
            tv.jira.request_if_older_than(STALE, true);
            tv.pr.request_if_older_than(STALE, true);
            self.save();
        } else if folded.is_some() {
            self.save();
        }
        self.zoom_to_selected();
    }

    /// Marks the selected ticket's comments and reviews read, as `select` does: for a refresh that
    /// landed while it's selected, or a selection that moved without `select` (the ticket closed
    /// or its project removed). Not while the tiles hide it (`selection_in_sight`). Returns
    /// whether anything changed, to save.
    pub(super) fn mark_selected(&mut self) -> bool {
        let Some(i) = self.selection_in_sight() else { return false };
        self.tickets.get_mut(i).is_some_and(TicketView::mark_seen)
    }

    /// Moves through visible tickets in sidebar order.
    fn step(&mut self, dir: isize) {
        // Tiles shows every project, folded in the sidebar or not.
        let order = self.ordered(!self.tiled());
        if order.is_empty() {
            if !self.tickets.is_empty() {
                let prefix = crate::keys::prefix();
                self.warn(format!("Every project is folded: {prefix} Z unfolds them"));
            }
            return;
        }
        let n = order.len().cast_signed();
        let i = match order.iter().position(|&i| i == self.sel) {
            Some(here) => (here.cast_signed() + dir).rem_euclid(n),
            None => 0,
        };
        self.select(order[i.cast_unsigned()]);
    }

    /// The project `ctrl+a n` and `ctrl+a ,` open on: the one whose header was last clicked or
    /// dragged, so an empty project can be picked too, else the selected card's.
    pub fn current_project(&self) -> Option<usize> {
        if self.session_hidden() {
            return self.tile_project();
        }
        let header = self.header_project.as_ref();
        header
            .and_then(|repo| self.projects.iter().position(|p| &p.repo == repo))
            .or_else(|| self.tickets.get(self.sel).and_then(|tv| self.project_of(&tv.t)))
    }

    pub fn toggle_project(&mut self, p: usize) {
        let proj = &mut self.projects[p];
        proj.collapsed = !proj.collapsed;
        self.save();
    }

    /// `ctrl+a Z`: folds every project while any is open, else unfolds them all.
    pub fn toggle_all_projects(&mut self) {
        if self.projects.is_empty() {
            return;
        }
        let fold = self.projects.iter().any(|p| !p.collapsed);
        for proj in &mut self.projects {
            proj.collapsed = fold;
        }
        // Folding put the list at its top; unfolded, it goes back to the selected card.
        self.sidebar_scroll.asked |= !fold;
        self.save();
    }
}

/// The toast while a quit waits for the worktree removals of tickets `names`.
fn quit_waits_for(names: &[&str]) -> String {
    match names {
        [one] => format!("Quitting once {one}'s worktree is removed"),
        many => format!("Quitting once the worktrees of {} are removed", many.join(", ")),
    }
}

/// How often, at most, the ledger of what sessions cost is saved while it changes.
const SPEND_EVERY: Duration = Duration::from_secs(60);

/// How old a temporary file beside the status files is before it's taken as left behind.
const STALE_TEMP: Duration = Duration::from_secs(600);

fn unsaved(path: &Path, e: &anyhow::Error) -> String {
    format!("Couldn't save {}: {e}; changes are kept only until taskman quits", store::tilde(path))
}

#[cfg(test)]
mod tests {
    use super::{quit_waits_for, take_leftover_status};
    use crate::store::{self, Saved, Ticket};

    /// Only a detach that detached nobody says so, with the way out; binding and unbinding
    /// quietly.
    #[test]
    fn a_detach_that_failed_says_how_to_detach() {
        use super::{Level, Msg, Step, detach_reply};
        let warned = detach_reply(Step::Detach, false);
        let Some(Msg::Toast(Level::Warn, why)) = warned else { panic!("no warning") };
        assert_eq!(why, "Couldn't detach: press tmux's prefix, then d");
        assert!(detach_reply(Step::Detach, true).is_none());
        for step in [Step::Arm, Step::Disarm] {
            assert!(detach_reply(step, false).is_none() && detach_reply(step, true).is_none());
        }
    }

    /// A save writes format 3 while a clone has a record or a session is sandboxed, and a state
    /// with neither exactly as it did before there were records.
    #[test]
    fn a_save_writes_format_3_only_with_a_sandbox() {
        let mut app = crate::app::test_support::acme_app();
        let path = store::state_dir().join("tickets.json");
        app.try_save().unwrap();
        let before = std::fs::read(&path).unwrap();
        let read = |b: &[u8]| serde_json::from_slice::<serde_json::Value>(b).unwrap();
        assert_eq!(read(&before)["format"], 1);
        assert!(!String::from_utf8_lossy(&before).contains("clone"));
        app.clones.push(crate::clone::tests::record(crate::clone::Stage::Ready));
        app.try_save().unwrap();
        let with = read(&std::fs::read(&path).unwrap());
        assert_eq!(
            (with["format"].as_u64(), with["clones"].as_array().map(Vec::len)),
            (Some(3), Some(1))
        );
        app.clones.clear();
        app.try_save().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        app.tickets[0].t.sandboxed = true;
        app.try_save().unwrap();
        let with = read(&std::fs::read(&path).unwrap());
        assert_eq!(
            (with["format"].as_u64(), &with["tickets"][0]["sandboxed"]),
            (Some(3), &true.into())
        );
    }

    #[test]
    fn says_which_removals_a_quit_waits_for() {
        assert_eq!(quit_waits_for(&["ENG-52"]), "Quitting once ENG-52's worktree is removed");
        assert_eq!(
            quit_waits_for(&["ENG-52", "ENG-53"]),
            "Quitting once the worktrees of ENG-52, ENG-53 are removed"
        );
    }

    /// tickets.json as older versions saved it, before tickets were told apart by project.
    const SAVED_BY_KEY: &str = r#"{
  "projects": [
    { "name": "acme", "repo": "/src/acme", "tracker": { "provider": "linear", "site": "acme", "key": "ENG" }, "collapsed": false,
      "closed_agents": [ { "name": "tester", "session_id": "sid-tester", "role": "Test PRs" } ] },
    { "name": "notes", "repo": "/src/notes", "tracker": { "provider": "local", "site": "workplan", "key": "WP" }, "collapsed": true }
  ],
  "tickets": [
    { "key": "ENG-52", "repo": "/src/acme", "cwd": "/src/acme-ENG-52", "branch": "eng-52-login", "session_id": "sid-52",
      "seen_jira": ["c1"], "seen_gh": ["r:9"], "created_worktree": true },
    { "key": "ENG-53", "repo": "/src/acme", "cwd": "/src/acme-ENG-53", "cli": "codex", "branch": "eng-53", "session_id": "sid-53",
      "seen_jira": null, "seen_gh": null, "base": { "key": "ENG-52", "branch": "eng-52-login" } },
    { "key": "acme-lead", "repo": "/src/acme", "cwd": "/src/acme", "branch": null, "session_id": "sid-lead",
      "seen_jira": null, "seen_gh": null, "agent": "lead", "role": "Coordinate the tickets" },
    { "key": "WP-1", "repo": "/src/notes", "cwd": "/src/notes", "branch": null, "session_id": null, "seen_jira": null,
      "seen_gh": null, "pending_worktree": { "error": "fetch failed" } }
  ],
  "selected": 2,
  "ui": { "sidebar_collapsed": false, "show_jira": true, "show_comments": true, "show_gh": false, "codex_explained": true }
}"#;

    #[test]
    fn upgrades_saved_state_and_status_files_from_0_4_16() {
        let dir = crate::store::scratch::dir().join("upgrade");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("status")).unwrap();
        std::fs::write(dir.join("tickets.json"), SAVED_BY_KEY).unwrap();
        let mut saved: Saved = store::read_json(&dir.join("tickets.json")).unwrap();

        // Every ticket and agent loads as it was, conversations included.
        let ids: Vec<_> =
            saved.tickets.iter().map(|t| (t.key.as_str(), t.session_id.as_deref())).collect();
        assert_eq!(
            ids,
            [
                ("ENG-52", Some("sid-52")),
                ("ENG-53", Some("sid-53")),
                ("acme-lead", Some("sid-lead")),
                ("WP-1", None)
            ]
        );
        assert_eq!(saved.projects[0].closed_agents[0].session_id, "sid-tester");
        assert_eq!(saved.tickets[1].base.as_ref().map(|b| b.key.as_str()), Some("ENG-52"));

        // The status folder as older versions left it: by key alone. ENG-52's conversation changed
        // after the last save (taskman was killed, say); the agent's file has what was saved.
        let status = dir.join("status");
        let old = |key: &str| store::legacy_status_file_in(&status, key);
        let record = |sid: &str, ts: i64| {
            crate::hook::status_record(crate::status_file::HookState::Done, Some(sid), None, "", ts)
                .to_string()
        };
        std::fs::write(old("ENG-52"), record("sid-52-new", 20)).unwrap();
        std::fs::write(old("ENG-52").with_extension("gh"), "1").unwrap();
        std::fs::write(old("acme-lead"), record("sid-lead", 10)).unwrap();
        let in_dir = |t: &Ticket| store::status_file_in(&status, &t.repo, &t.key);
        assert!(take_leftover_status(&mut saved.tickets, in_dir, old, |_| false, |_| false));
        let ids: Vec<_> = saved.tickets.iter().map(|t| t.session_id.as_deref()).collect();
        assert_eq!(ids, [Some("sid-52-new"), Some("sid-53"), Some("sid-lead"), None]);
        assert!(
            !old("ENG-52").exists()
                && !old("ENG-52").with_extension("gh").exists()
                && !old("acme-lead").exists()
        );

        // Saved again, nothing else changed.
        let mut before: serde_json::Value = serde_json::from_str(SAVED_BY_KEY).unwrap();
        before["tickets"][0]["session_id"] = "sid-52-new".into();
        let after = serde_json::to_value(&saved).unwrap();
        for (a, b) in
            after["tickets"].as_array().unwrap().iter().zip(before["tickets"].as_array().unwrap())
        {
            for (k, v) in b.as_object().unwrap() {
                assert_eq!(&a[k], v, "{k} of {}", b["key"]);
            }
        }
        assert_eq!(after["projects"][0]["closed_agents"], before["projects"][0]["closed_agents"]);

        // Each session resumes its conversation under the name it had: its key, still unique.
        let t = &saved.tickets[0];
        let name = store::session_name(t, &saved.projects, &saved.tickets, &[]);
        let args = t.cli.args(&name, "Brief", t.session_id.as_deref(), &[]);
        assert_eq!(args[..4], ["--resume", "sid-52-new", "--name", "ENG-52"]);
        let codex = &saved.tickets[1];
        let args = codex.cli.args(&codex.key, "Brief", codex.session_id.as_deref(), &[]);
        assert_eq!(args[args.len() - 2..], ["resume", "sid-53"]);

        // Once another project has the key, a file by key alone could be either's: it's cleared
        // and never taken.
        saved.tickets.push(
            serde_json::from_value(
                serde_json::json!({ "key": "WP-1", "repo": "/src/acme", "cwd": "/src/acme" }),
            )
            .unwrap(),
        );
        std::fs::write(old("WP-1"), record("sid-wp", 30)).unwrap();
        std::fs::create_dir_all(in_dir(&saved.tickets[4]).parent().unwrap()).unwrap();
        std::fs::write(in_dir(&saved.tickets[4]), record("sid-acme-wp", 40)).unwrap();
        assert!(take_leftover_status(&mut saved.tickets, in_dir, old, |_| false, |_| false));
        assert_eq!(saved.tickets[3].session_id, None);
        assert_eq!(saved.tickets[4].session_id.as_deref(), Some("sid-acme-wp"));
        assert!(!old("WP-1").exists());

        // The agent's last session switched onto ENG-52's conversation (a Claude Code race): the
        // agent keeps its own, so the two never resume one conversation.
        std::fs::write(in_dir(&saved.tickets[2]), record("sid-52-new", 50)).unwrap();
        assert!(!take_leftover_status(&mut saved.tickets, in_dir, old, |_| false, |_| false));
        assert_eq!(saved.tickets[2].session_id.as_deref(), Some("sid-lead"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
