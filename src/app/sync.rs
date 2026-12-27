//! Work in the background: tracker and PR fetches on their schedule (`Remote`), worktree creation,
//! and the messages threads send back (`Msg`, through a `Sender`, which wakes the event loop for
//! them), which `drain_messages` applies on each tick.

use super::forms::Check;
use super::{App, Id, Level, Mode};
use crate::session::Wake;
use crate::store::{self, Base, Ticket};
use crate::tracker::{Access, FetchError, Issue, Text};
use crate::{add, github, keys, selection, worktree};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

// The ticket on screen refreshes often; the others refresh in the background.
const JIRA_SELECTED: Duration = Duration::from_secs(30);
const JIRA_BACKGROUND: Duration = Duration::from_secs(180);
const GH_SELECTED: Duration = Duration::from_secs(20);
const GH_BACKGROUND: Duration = Duration::from_secs(60);
/// How often the selected ticket's project is looked at for a GitHub remote, while it has none.
const REMOTE_LOOK: Duration = Duration::from_secs(60);
/// Switching to a ticket, or Claude finishing a turn, refreshes data older than this.
pub(super) const STALE: Duration = Duration::from_secs(30);

/// Data fetched in the background. Keeps the last good value when a refresh fails.
pub struct Remote<T> {
    pub data: Option<T>,
    pub error: Option<String>,
    pub loading: bool,
    /// When the last successful fetch finished.
    pub fetched_at: Option<Instant>,
    last_attempt: Option<Instant>,
    /// Refresh on the next tick regardless of the interval.
    pub(super) force: bool,
    /// Whether the forced refresh is one the user is waiting on (and so shows a spinner).
    force_loud: bool,
    /// Whether the fetch in flight shows a spinner. Routine refreshes stay quiet.
    pub loud: bool,
    /// The latest fetch's id (`App::fetches`), which its reply carries (`Msg::Jira`, `Msg::Pr`).
    /// A reply with another id is an earlier fetch's, or an earlier ticket's with this key, and
    /// is dropped (`expects`): otherwise one that lands late overwrites newer data as fresh.
    fetch: u64,
}

impl<T> Remote<T> {
    pub(super) fn new() -> Self {
        Self {
            data: None,
            error: None,
            loading: false,
            fetched_at: None,
            last_attempt: None,
            force: false,
            force_loud: false,
            loud: false,
            fetch: 0,
        }
    }

    pub(super) fn due(&self, every: Duration) -> bool {
        !self.loading && (self.force || self.last_attempt.is_none_or(|t| t.elapsed() >= every))
    }

    /// A fetch with this id starts; its reply is the one to take.
    pub(super) fn start(&mut self, id: u64) {
        self.loading = true;
        // The first load shows a spinner too: the panel has nothing else to show yet.
        self.loud = self.force_loud || self.data.is_none();
        self.force = false;
        self.force_loud = false;
        self.last_attempt = Some(Instant::now());
        self.fetch = id;
    }

    /// Expects this fetch's reply without a spinner: for worktree creation's fetch, which waits
    /// for a token that may never be read, and so can't hold `loading`.
    pub(super) fn expect(&mut self, id: u64) {
        self.fetch = id;
    }

    /// Whether a reply with this id is the latest fetch's.
    pub(super) fn expects(&self, id: u64) -> bool {
        self.fetch == id
    }

    pub(super) fn finish(&mut self, res: Result<T, String>) {
        self.loading = false;
        match res {
            Ok(v) => {
                self.data = Some(v);
                self.error = None;
                self.fetched_at = Some(Instant::now());
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// Refresh now. `loud` shows a spinner: for refreshes the user asked for or is waiting on.
    pub(super) fn request(&mut self, loud: bool) {
        self.force = true;
        self.force_loud |= loud;
    }

    pub(super) fn request_if_older_than(&mut self, age: Duration, loud: bool) {
        if self.fetched_at.is_none_or(|t| t.elapsed() >= age) {
            self.request(loud);
        }
    }
}

/// A folder's latest check of whether it can show PRs (`App::check_github`).
pub(super) struct GhCheck {
    started: Instant,
    /// Shared with the check's thread, which drops its copy however it ends.
    running: Arc<()>,
    /// The remotes' hosts the last answer went by; None when it isn't a git repository, or when
    /// that's not known.
    hosts: Option<Vec<String>>,
}

pub(super) enum Msg {
    /// A tracker fetch finished: the fetch's id (`Remote::start`), its ticket and what it found.
    Jira(u64, Id, Result<Issue, String>),
    /// A PR lookup finished: the lookup's id, its ticket, what it found (boxed: a PR in full is
    /// several times the size of any other message) and the worktree git found for the ticket.
    Pr(u64, Id, Box<Result<github::Lookup, String>>, Option<(PathBuf, String)>),
    /// A worktree was created, or failed: the creation's id (`TicketView::creation_id`), its
    /// ticket, and the base it was asked to start from.
    Worktree(u64, Id, Result<worktree::Created, String>, Option<Base>),
    Removed(Result<String, String>),
    /// `prefix S`'s check of a ticket's worktree, for its dialog.
    SwitchCheck(u64, Box<Result<worktree::RemoveCheck, String>>),
    /// `prefix S` removed a ticket's worktree, or didn't, to make its clone.
    Switched(Id, Result<String, String>),
    /// A `taskman close` request's PR lookups finished: it can close (`close_next`).
    Close(String, add::Request),
    /// A `taskman close` request finished; the toast.
    Closed(String),
    /// The tickets a session's `taskman add --new` asked for, which the user approved, were
    /// created or not: the request's inbox id, the request, and each one's outcome in order.
    Created(String, add::Request, Vec<Result<crate::tracker::Created, String>>),
    /// A decision the user approved is posted, or couldn't be: the request, and its number.
    Decided(add::Request, Result<u64, String>),
    /// A renamed agent's posts are under its new key, or why some may not be.
    PostsMoved(Result<(), String>),
    /// Whether a project's folder can show PRs, checked again, and the GitHub account of the
    /// project's it was checked for (`Project::github_account`), with the remotes' hosts it went
    /// by (`GhCheck::hosts`).
    Gh(PathBuf, Option<String>, Option<Vec<String>>, github::Gh),
    /// An account's token, read from its source (`env:`, `cmd:` or `keychain:`).
    Token(String, Result<String, String>),
    /// A form's check finished: the form's `checking` id and what it found, or Err when it
    /// panicked.
    Checked(u64, Result<Check, String>),
    /// The close dialog's worktree check finished (`App::close_checking`): its id, the ticket it
    /// checked, and what `worktree::removal_check` found, or Err when git failed or it panicked.
    CloseChecked(u64, Id, Result<Option<worktree::RemoveCheck>, String>),
    /// Text went to the clipboard, or no command could take it; with what the toast calls it.
    Copied(String, selection::Copied, Option<String>),
    /// A notification no desktop command showed: its text, for the terminal (`notify::escape`).
    Notify(String),
    Toast(Level, String),
    /// What a project form's account can see to pick the ticket prefix from: the listing's id
    /// (`Choices`), and the list.
    Choices(u64, Result<Vec<crate::tracker::Choice>, String>),
    /// The folders in one, for the new project form's Path (`App::list_folders`): which was read,
    /// what's in it so far, and whether that's all, as the read is over.
    Folders(PathBuf, Result<super::folders::Listing, String>, bool),
    /// The accounts gh is logged into on a host, for a project's GitHub account picker.
    GhAccounts(String, Result<Vec<crate::gh_auth::Account>, String>),
    /// The token of a project's own GitHub account, for one start of a session: the read's id
    /// (`App::gh_token_wait`), and the token or why it couldn't be read.
    GhToken(u64, Result<crate::gh_auth::Token, String>),
    /// What a CLI answered question `id` for its version (`App::version_wait`); None when it
    /// didn't in time.
    CliVersion(u64, Option<String>),
    /// A project's open issues, for the Add form: the request that listed them, and the list.
    OpenIssues(super::add_form::Listing, Result<Vec<crate::tracker::Listed>, String>),
    /// The folder a `taskman project add` request names was looked at: the look's number
    /// (`project_ask::Looks`), and what's there.
    Looked(u64, Result<super::projects::Looked, String>),
    /// The multiplexer taskman runs in has the same prefix (`prefix_tip`).
    PrefixTip(String),
    /// The CLI the welcome screen's Enter starts, or None: none is installed (`welcome.rs`).
    CliFound(Option<store::Cli>),
    /// The OS keychain to save tokens to, or None: there's none.
    Keychain(Option<crate::keychain::Keychain>),
    /// What Claude Code's folder lacked at taskman's start, of what the offer makes
    /// (`App::look_at_config`).
    #[cfg(target_os = "linux")]
    ConfigAbsent(Vec<String>),
    /// A session's process tree was looked at (`App::scan`): its ticket, the start it belongs to,
    /// why, and the pids under its CLI.
    Scanned(Id, String, super::sleep::Scan, Result<std::collections::HashSet<u32>, String>),
    /// `claude stop` finished for a session blocked by a background copy: its ticket, the start
    /// it belongs to and the outcome.
    BackgroundStopped(Id, String, Result<(), String>),
    /// What the bug report link fills in about the machine was looked up.
    Machine(super::help::Machine),
    /// A session's log was read (`prefix d`): its ticket, and its turns, newest first.
    Turns(Id, Vec<crate::events_log::Entry>),
    /// The latest message in each ticket's log that changed (`App::poll_board`).
    LatestMessages(Vec<super::turns::LatestMessage>),
    /// The CLI of a fork asked for answered what it can do, or the probe panicked.
    Forked(super::fork::ForkAsk, Result<crate::coding_cli::ForkProbe, String>),
    /// A session's CLI took the wake-up for a message, or didn't: the message's number.
    Queued(u64, Result<(), String>),
    /// The account's usage limits a resumed session's transcript last held, read as it started
    /// (`App::read_limits`): its ticket, and the reading.
    Limits(Id, crate::limits::Reading),
    /// A sandboxed session's clone's worker reported (`clones::Reply`).
    #[cfg(target_os = "linux")]
    Clone(super::clones::Reply),
    /// A sandboxed start's preflight answered (`preflight::Reply`).
    #[cfg(target_os = "linux")]
    Preflight(Box<super::preflight::Reply>),
}

/// Where the threads send their `Msg`s: the App's channel, and the event loop's wake-up pipe
/// (`session::Wake`), so that a reply is applied as it comes, not at the loop's next tick.
#[derive(Clone)]
pub(super) struct Sender {
    tx: mpsc::Sender<Msg>,
    wake: Wake,
}

impl Sender {
    /// The channel the App reads its messages from, and its sending end, which wakes `wake`.
    pub(super) fn channel(wake: Wake) -> (Self, mpsc::Receiver<Msg>) {
        let (tx, rx) = mpsc::channel();
        (Self { tx, wake }, rx)
    }

    /// Err once the App is gone, as `mpsc::Sender::send`, without the message back. The wake-up
    /// comes after the message, so the pass it wakes finds it.
    pub(super) fn send(&self, msg: Msg) -> Result<(), mpsc::SendError<()>> {
        self.tx.send(msg).map_err(|_| mpsc::SendError(()))?;
        self.wake.wake();
        Ok(())
    }
}

/// Runs the work of a thread whose message something waits for: a panel loading, a form checking,
/// a session waiting for its worktree. A panic in the work (a bug: in a parser, say) would end the
/// thread without a word and leave that waiting for good, with `r` doing nothing, so the thread
/// reports it instead (`util::caught`). The panic hook has written it to panics.log.
#[derive(Clone)]
pub(super) struct Reporter {
    tx: Sender,
    #[cfg(test)]
    panics: bool,
}

impl Reporter {
    /// Runs `f`; Err when it panicked.
    pub(super) fn caught<T>(&self, f: impl FnOnce() -> T) -> Result<T, String> {
        #[cfg(test)]
        let panics = self.panics;
        crate::util::caught(move || {
            #[cfg(test)]
            if panics {
                std::panic::panic_any(crate::util::TestPanic);
            }
            f()
        })
    }

    /// `caught`, with an error toast saying that taskman hit a bug `what` (`"fetching ENG-52"`)
    /// when it panicked. Sent before the caller's own message, so the toast is in by the time
    /// what waited stops waiting.
    pub(super) fn reported<T>(&self, what: &str, f: impl FnOnce() -> T) -> Result<T, String> {
        self.caught(f).inspect_err(|_| {
            let msg = format!("taskman hit a bug {what}; details in {}", store::panics_log());
            let _ = self.tx.send(Msg::Toast(Level::Error, msg));
        })
    }

    pub(super) fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
    }

    /// Runs `work` on a thread, which sends the message it returns; when it panicked, the one
    /// `failed` makes of the error instead (see `reported`).
    pub(super) fn spawn(
        self,
        what: String,
        work: impl FnOnce() -> Msg + Send + 'static,
        failed: impl FnOnce(String) -> Msg + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(store::job(move || {
            let msg = self.reported(&what, work).unwrap_or_else(failed);
            let _ = self.tx.send(msg);
        }))
    }

    /// Looks up the PRs of tickets in `repo` (`pr_lookups`) and sends each one's `Msg::Pr` with
    /// its lookup's id; when the lookup panicked, the failure for each of them.
    pub(super) fn send_lookups(
        &self,
        repo: &Path,
        login: Option<&str>,
        ids: Vec<(u64, String)>,
        wanted: Vec<github::Wanted>,
        clones: &[crate::clone::Record],
    ) {
        let keys: Vec<&str> = ids.iter().map(|(_, k)| k.as_str()).collect();
        let what = format!("looking up the PRs of {}", keys.join(", "));
        let found = match self.reported(&what, || pr_lookups(repo, login, wanted, clones)) {
            Ok(found) => found,
            Err(e) => ids.iter().map(|_| (Err(e.clone()), None)).collect(),
        };
        for ((n, key), (res, wt)) in ids.into_iter().zip(found) {
            self.send(Msg::Pr(n, (repo.to_path_buf(), key), Box::new(res), wt));
        }
    }
}

/// Whether a ticket's PR lookup keeps the details it shows when the list finds the PR unchanged
/// (`github::Wanted::shown`), rather than fetching them again. The selected ticket's are fetched on
/// each of its refreshes, and so are those of a refresh someone waits on (`loud`): the user's own,
/// or the hook's after Claude pushed or ran gh. In the background, a check finishing while others
/// still run waits for the ticket to be selected: it doesn't change what the list reads.
fn keeps_details(selected: bool, loud: bool) -> bool {
    !selected && !loud
}

/// What a PR lookup found for a ticket, and the worktree git found for it.
pub(super) type LookedUp = (Result<github::Lookup, String>, Option<(PathBuf, String)>);

/// Looks up the PRs of tickets in `repo`, in order: one that `closes` each one's issue, else on
/// its worktree's branch, else on the branch it remembers; each with the worktree git found for
/// it. git lists the worktrees once, and gh lists the PRs of them all in one query, as the
/// project's own GitHub account (`login`) when it names one. No worktree is taken in a sandboxed
/// ticket's clone (`clones`), nor where it can't be told.
pub(super) fn pr_lookups(
    repo: &Path,
    login: Option<&str>,
    mut wanted: Vec<github::Wanted>,
    clones: &[crate::clone::Record],
) -> Vec<LookedUp> {
    let list = github::worktrees(repo).unwrap_or_default();
    let worktrees = picked(&list, &wanted, clones);
    for (w, wt) in wanted.iter_mut().zip(&worktrees) {
        if let Some((_, b)) = wt {
            w.branch = Some(b.clone());
        }
    }
    let caller = github::Caller::new(repo, login);
    let found = github::fetch_all(repo, &wanted, |args| caller.run(args));
    found.into_iter().zip(worktrees).collect()
}

/// The worktree of git's `list` each of `wanted` takes. A clone ticket's branch is its own: no
/// worktree found for its key is taken: its clone is its only folder. Nor is a worktree git still
/// lists where a clone now is, or where it can't be told, for an ordinary ticket, which would work
/// in a clone.
fn picked(
    list: &[github::Worktree],
    wanted: &[github::Wanted],
    clones: &[crate::clone::Record],
) -> Vec<Option<(PathBuf, String)>> {
    let ordinary = |path: &PathBuf| matches!(crate::clone::owner_of(path, clones), Ok(None));
    (wanted.iter())
        .map(|w| if w.own_branch { None } else { github::pick_worktree(list, &w.key, &w.taken) })
        .map(|wt| wt.filter(|(path, _)| ordinary(path)))
        .collect()
}

/// Whether a folder's remotes are on other hosts `now` than those `known` from its last answer. Not
/// when git doesn't list them: the folder is no repository yet, or git failed this once.
fn new_hosts(now: &Option<Vec<String>>, known: &Option<Vec<String>>) -> bool {
    now.is_some() && now != known
}

impl App {
    /// Starts the threads that report back even when their work panics.
    pub(super) fn reporter(&self) -> Reporter {
        Reporter {
            tx: self.tx.clone(),
            #[cfg(test)]
            panics: self.panics,
        }
    }

    /// Applies what the background threads sent. On the UI thread, each tick, and at a quit that
    /// waits for a worktree without the event loop (`main::shutdown`).
    pub fn drain_messages(&mut self) {
        let mut changed = false;
        let mut fetched = false;
        let mut toasts = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            self.dirty.store(true, Ordering::Relaxed);
            match msg {
                // Matched by fetch, not key alone: a reply that lands after the tracker changed,
                // or after the ticket closed and was added again, is older than what the panel
                // shows, or another workspace's or ticket's.
                Msg::Jira(n, (repo, key), res) => {
                    let Some(tv) = self.tickets.iter_mut().find(|tv| tv.t.is(&repo, &key)) else {
                        continue;
                    };
                    if !tv.jira.expects(n) {
                        continue;
                    }
                    tv.jira.finish(res);
                    changed |= tv.baseline_seen();
                    fetched = true;
                }
                Msg::Pr(n, (repo, key), res, worktree) => {
                    let Some(tv) = self.tickets.iter_mut().find(|tv| tv.t.is(&repo, &key)) else {
                        continue;
                    };
                    if !tv.pr.expects(n) {
                        continue;
                    }
                    // gh was removed or logged out since the last check: hide the panel until
                    // the next.
                    let gh = (*res).as_ref().err().and_then(|e| github::Gh::from_error(e));
                    changed |= tv.take_pr(*res, worktree);
                    if let Some(gh) = gh
                        && self.gh_checked(repo.clone(), gh)
                    {
                        changed = true;
                        // The remotes aren't those of the last check any more.
                        if let Some(check) = self.gh_checks.get_mut(&repo) {
                            check.hosts = None;
                        }
                    }
                    fetched = true;
                }
                Msg::Worktree(n, (repo, key), res, base) => {
                    let closed = self.closed_creating.remove(&n);
                    // Matched by creation, not key: the ticket may have closed and been added
                    // again since, and this worktree isn't the new one's.
                    let mine = |tv: &super::TicketView| tv.creating && tv.creation_id == n;
                    let Some(i) = self.tickets.iter().position(mine) else {
                        // Gone without a close (its project was deleted, say): it stays.
                        let keep = closed.is_none_or(|c| c.keep);
                        if let Ok(c) = res
                            && let Some(t) = self.created_after_close(repo, key, c, keep)
                        {
                            toasts.push((Level::Warn, t));
                        }
                        continue;
                    };
                    let key = self.qualified(&self.tickets[i].t);
                    let tv = &mut self.tickets[i];
                    tv.creating = false;
                    tv.creation = None;
                    changed = true;
                    toasts.push(match res {
                        Ok(c) => {
                            let level = if c.note.is_some() { Level::Warn } else { Level::Info };
                            let note = c.note.map(|n| format!("; {n}")).unwrap_or_default();
                            let on = base
                                .as_ref()
                                .filter(|_| c.stacked)
                                .map(|b| format!(", stacked on {}", b.key))
                                .unwrap_or_default();
                            let msg = format!(
                                "{key} works in {} on {}{on}{note}",
                                store::tilde(&c.path),
                                c.branch
                            );
                            if c.stacked {
                                tv.t.base = base;
                            }
                            tv.t.cwd = c.path;
                            tv.t.branch = Some(c.branch);
                            // Not when the folder already was the branch's worktree, unless
                            // taskman had started it there: someone else's, which closing the
                            // ticket must leave.
                            tv.t.created_worktree = c.made;
                            let pending = tv.t.pending_worktree.take().unwrap_or_default();
                            // The kept clone's last commits that its branch didn't take: where.
                            let (level, msg) = match &pending.left {
                                Some(left) => (Level::Warn, format!("{msg}; {left}")),
                                None => (level, msg),
                            };
                            tv.t.made_branch = c.branch_made.then(|| tv.t.branch.clone()).flatten();
                            (level, msg)
                        }
                        // The session waits rather than editing the shared checkout; see
                        // `draw_claude`. git leaves no worktree when it fails, so whatever is in
                        // the folder by the next try isn't taskman's.
                        Err(e) => {
                            let msg = format!("Couldn't create {key}'s worktree: {e}");
                            let pending = tv.t.pending_worktree.get_or_insert_default();
                            (pending.error, pending.making) = (Some(e), None);
                            (Level::Error, msg)
                        }
                    });
                }
                #[cfg(target_os = "linux")]
                // Saved as each is applied.
                Msg::Clone(reply) => self.on_clone(reply),
                #[cfg(target_os = "linux")]
                Msg::Preflight(reply) => self.preflown(*reply),
                Msg::Removed(res) => {
                    toasts.push(match res {
                        Ok(done) => (Level::Info, done),
                        Err(e) => (Level::Warn, format!("Kept the worktree: {e}")),
                    });
                }
                Msg::SwitchCheck(n, check) => self.switch_checked(n, *check),
                Msg::Switched(id, res) => self.left_worktree(&id, res),
                Msg::Close(id, req) => self.closing.push_back((id, req)),
                Msg::Closed(text) => toasts.push((Level::Info, text)),
                Msg::Created(id, req, made) => self.created(&id, &req, made),
                Msg::Decided(req, res) => self.decided(&req, res),
                Msg::PostsMoved(Ok(())) => {}
                Msg::PostsMoved(Err(e)) => toasts.push((Level::Error, e)),
                Msg::Notify(text) => {
                    let tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
                    self.notify_out.push(crate::notify::escape(&text, tmux));
                }
                Msg::Copied(text, copied, label) => {
                    if copied == selection::Copied::Osc52 {
                        let write = crate::session::ClipboardWrite::own(&text);
                        self.clipboard_out.push(crate::session::Outgoing { write, from: None });
                    }
                    toasts.push((
                        Level::Info,
                        match label {
                            Some(what) => selection::described(&copied, &what),
                            None => selection::toast(&copied, &text),
                        },
                    ));
                }
                Msg::Toast(level, msg) => toasts.push((level, msg)),
                Msg::PrefixTip(tip) => {
                    self.prefs.prefix_tip_shown = true;
                    self.save();
                    // Shown once, at start, so it stays longer than a toast's 4s.
                    self.toast_for(tip, Duration::from_secs(8));
                }
                // Saved, for the next start's first frame.
                // Checked for the account the project had before: stale. Keyed on the account
                // alone, as a host taskman changes comes with a save, which checks again.
                Msg::Gh(repo, login, ..) if login != self.github_login(&repo) => {}
                Msg::Gh(repo, _, hosts, gh) => {
                    let known = (self.gh_checks.get_mut(&repo))
                        .and_then(|c| std::mem::replace(&mut c.hosts, hosts.clone()));
                    // "No GitHub remote" was said of other remotes: with gh not answering for
                    // these, that's what there is to say, not the old answer.
                    let outdated = match self.github.get(&repo) {
                        Some(github::Gh::NotGit) => hosts.is_some(),
                        Some(github::Gh::NoRemote) => known.is_some() && known != hosts,
                        _ => false,
                    };
                    if gh == github::Gh::Unanswered && outdated {
                        self.github.remove(&repo);
                    }
                    changed |= self.gh_checked(repo, gh);
                }
                Msg::Keychain(k) => self.keychain_probed(k),
                Msg::CliFound(cli) => self.cli_found(cli),
                Msg::Looked(n, found) => self.folder_looked_at(n, found),
                #[cfg(target_os = "linux")]
                Msg::ConfigAbsent(absent) => self.config_looked_at(&absent),
                Msg::Machine(m) => self.machine_found(m),
                Msg::Turns(id, turns) => self.turns_read(&id, turns),
                Msg::LatestMessages(read) => self.latest_messages_read(read),
                Msg::Forked(ask, probe) => self.forked(&ask, probe),
                // Redrawn like every message (above): one comes as a resumed session starts, so
                // a frame drawn for nothing costs less than telling whether the line changed.
                Msg::Limits(id, reading) => self.limits_read(&id, reading),
                Msg::Queued(id, res) => self.wake_up_queued(id, res),
                Msg::Scanned(id, launch, kind, found) => self.scanned(&id, &launch, kind, found),
                Msg::BackgroundStopped(id, launch, res) => {
                    self.background_stopped(&id, &launch, res);
                }
                Msg::Token(source, token) => {
                    self.trackers.token_read(&source, token, &self.config, &self.projects);
                    let uses = |app: &Self, t: &Ticket| {
                        let tracker =
                            app.project_of(t).and_then(|p| app.projects[p].tracker.as_ref());
                        tracker
                            .and_then(|t| app.config.account_for(t))
                            .is_some_and(|i| app.config.accounts[i].token == source)
                    };
                    let stale: Vec<usize> = (0..self.tickets.len())
                        .filter(|&i| uses(self, &self.tickets[i].t))
                        .collect();
                    for i in stale {
                        self.tickets[i].jira.request(false);
                    }
                }
                Msg::OpenIssues(listing, res) => self.open_issues_listed(listing, res),
                Msg::Choices(id, got) => self.choices_listed(id, got),
                Msg::Folders(dir, got, over) => self.folders_read(&dir, got, over),
                Msg::GhAccounts(host, got) => self.gh_accounts_listed(&host, got),
                Msg::GhToken(id, got) => self.gh_token_read(id, got),
                Msg::CliVersion(id, version) => self.cli_version_read(id, version),
                Msg::CloseChecked(id, ticket, check) => self.close_checked(id, &ticket, check),
                Msg::Checked(id, check) => {
                    let form = match &mut self.mode {
                        Mode::Form(f) => f,
                        Mode::Settings(s) => &mut s.form,
                        _ => continue,
                    };
                    if form.checking != Some(id) {
                        continue;
                    }
                    form.checking = None;
                    match check {
                        Ok(check) => {
                            form.checked = Some(check);
                            self.submit_form();
                        }
                        // Enter checks again.
                        Err(e) => form.error = Some(e),
                    }
                }
            }
        }
        if fetched {
            changed |= self.mark_selected();
            self.note_events(false);
        }
        if changed {
            self.save();
        }
        for (level, t) in toasts {
            self.toast_at(level, t);
        }
    }

    pub(super) fn schedule_fetches(&mut self) {
        let access: Vec<Access> = self.tickets.iter().map(|tv| self.access(&tv.t)).collect();
        let report = self.reporter();
        for ((i, tv), access) in self.tickets.iter_mut().enumerate().zip(access) {
            let selected = i == self.sel;
            if tv.t.agent.is_some() {
                continue;
            }
            if let Access::Client(client) = access
                && client.remote()
                && tv.jira.due(if selected { JIRA_SELECTED } else { JIRA_BACKGROUND })
            {
                self.fetches += 1;
                let n = self.fetches;
                tv.jira.start(n);
                let id: Id = (tv.t.repo.clone(), tv.t.key.clone());
                let (what, failed) = (format!("fetching {}", id.1), id.clone());
                report.clone().spawn(
                    what,
                    move || {
                        let res = client.fetch(&id.1, Text::Plain).map_err(FetchError::repeated);
                        Msg::Jira(n, id, res)
                    },
                    move |e| Msg::Jira(n, failed, Err(e)),
                );
            }
        }
        for (repo, batch) in self.due_lookups() {
            let (mut ids, mut wanted) = (Vec::new(), Vec::new());
            for i in batch {
                let t = &self.tickets[i].t;
                let (closes, taken) = (self.closes(t), self.taken(&t.repo, &t.key));
                self.fetches += 1;
                let n = self.fetches;
                let tv = &mut self.tickets[i];
                tv.pr.start(n);
                ids.push((n, tv.t.key.clone()));
                let branch = tv.t.branch.clone();
                let shown = keeps_details(i == self.sel, tv.pr.loud)
                    .then(|| tv.pr.data.clone().flatten())
                    .flatten();
                let own_branch = tv.t.sandboxed || tv.t.clone_id.is_some();
                wanted.push(github::Wanted {
                    key: tv.t.key.clone(),
                    branch,
                    closes,
                    shown,
                    own_branch,
                    taken,
                });
            }
            let report = report.clone();
            let login = self.github_login(&repo);
            let clones = self.guards();
            std::thread::spawn(store::job(move || {
                report.send_lookups(&repo, login.as_deref(), ids, wanted, &clones);
            }));
        }
    }

    /// The tickets whose PRs to look up now, by repository: those due, and in a repository with
    /// one due, those three quarters of the way there. They share the repository's query, so
    /// tickets that fell out of step (refreshed when selected, or on a hook's signal) fall back in.
    fn due_lookups(&self) -> Vec<(PathBuf, Vec<usize>)> {
        let every = |i: usize| if i == self.sel { GH_SELECTED } else { GH_BACKGROUND };
        let can = |tv: &super::TicketView| {
            tv.t.agent.is_none()
                && self.github.get(&tv.t.repo).is_none_or(|g| *g == github::Gh::Ready)
        };
        let mut out: Vec<(PathBuf, Vec<usize>)> = Vec::new();
        for (i, tv) in self.tickets.iter().enumerate() {
            if can(tv) && tv.pr.due(every(i)) && !out.iter().any(|(r, _)| *r == tv.t.repo) {
                out.push((tv.t.repo.clone(), Vec::new()));
            }
        }
        for (i, tv) in self.tickets.iter().enumerate() {
            if let Some((_, batch)) = out.iter_mut().find(|(r, _)| *r == tv.t.repo)
                && can(tv)
                && tv.pr.due(every(i) * 3 / 4)
            {
                batch.push(i);
            }
        }
        out
    }

    pub(super) fn refresh_selected(&mut self) {
        // A token that failed (a locked password manager, say) is read again.
        self.rebuild_clients();
        if let Some(tv) = self.tickets.get_mut(self.sel) {
            tv.jira.request(true);
            tv.pr.request(true);
        }
        // A sandboxed ticket's branch, brought in from its clone.
        #[cfg(target_os = "linux")]
        self.want_import(self.sel, true);
        // And each project that lost gh: one login brings them all back (`gh_checked`).
        let selected = self.selected().map(|tv| tv.t.repo.clone());
        let lost = |repo: &PathBuf| self.github.get(repo).is_some_and(|gh| gh.lost());
        let others = self.projects.iter().map(|p| p.repo.clone());
        let others = others.filter(|repo| selected.as_ref() != Some(repo) && lost(repo));
        let repos = selected.iter().cloned().chain(others).collect();
        self.check_github(repos);
    }

    /// Checks again whether these folders can show PRs, in the background: gh may have been
    /// installed or logged in, or a remote added, since.
    pub(super) fn check_github(&mut self, repos: Vec<PathBuf>) {
        self.start_gh_check(repos, |_| true);
    }

    /// Checks the selected ticket's project again when it may have got a GitHub remote. git alone
    /// is asked, and nothing sent back, unless the remotes' hosts are new: gh would answer the
    /// same for the others, and asking it can bring up a keychain prompt.
    pub(super) fn look_for_remote(&mut self) {
        let Some(repo) = self.remote_look_due() else { return };
        let known = self.gh_checks.get(&repo).and_then(|c| c.hosts.clone());
        self.start_gh_check(vec![repo], move |repo| new_hosts(&github::folder_hosts(repo), &known));
    }

    /// The selected ticket's project, when it was last found to have no GitHub remote, a minute
    /// ago or more, and no check of it still runs (git can hang on a folder).
    fn remote_look_due(&self) -> Option<PathBuf> {
        let t = self.selected().map(|tv| &tv.t).filter(|t| t.agent.is_none())?;
        let none = matches!(self.github.get(&t.repo)?, github::Gh::NoRemote | github::Gh::NotGit);
        let due = self.gh_checks.get(&t.repo).is_none_or(|c| {
            c.started.elapsed() >= REMOTE_LOOK && Arc::strong_count(&c.running) == 1
        });
        (none && due).then(|| t.repo.clone())
    }

    /// Checks those of `repos` that `wanted`, asked on the check's thread, says to.
    fn start_gh_check(
        &mut self,
        repos: Vec<PathBuf>,
        wanted: impl Fn(&Path) -> bool + Send + 'static,
    ) {
        let (tx, running) = (self.tx.clone(), Arc::new(()));
        for repo in &repos {
            let hosts = self.gh_checks.remove(repo).and_then(|c| c.hosts);
            let check = GhCheck { started: Instant::now(), running: running.clone(), hosts };
            self.gh_checks.insert(repo.clone(), check);
        }
        let mut folders: Vec<_> =
            repos.into_iter().map(|r| (r.clone(), self.github_login(&r))).collect();
        std::thread::spawn(move || {
            let _running = running;
            folders.retain(|(repo, _)| wanted(repo));
            for ((repo, hosts, gh), (_, login)) in github::probe(&folders).into_iter().zip(folders)
            {
                let _ = tx.send(Msg::Gh(repo, login, hosts, gh));
            }
        });
    }

    /// Takes a check's answer for `repo`; true if it changed what's known. gh not answering says
    /// nothing about the setup, so a folder with an answer keeps it, saved and shown (a PR panel
    /// isn't hidden for a keyring locked a moment), and only one without is `Unanswered`: never
    /// answered for, or its answer dropped as its remotes had changed (`drain_messages`). A folder
    /// that could show PRs and has lost gh says so: they go from the screen, and nothing asks gh
    /// again by itself. As an error, which stays until a key, since it's said once.
    fn gh_checked(&mut self, repo: PathBuf, gh: github::Gh) -> bool {
        use github::Gh;
        match (gh, self.github.get(&repo).copied().filter(|g| g.saved())) {
            (Gh::Unanswered, Some(known)) => {
                // No GitHub remote as far as gh said: its hanging doesn't matter here.
                if !matches!(known, Gh::NoRemote | Gh::NotGit) {
                    self.gh_unanswered.insert(repo);
                }
                false
            }
            _ => {
                self.gh_unanswered.remove(&repo);
                let before = self.github.insert(repo.clone(), gh);
                if before == Some(Gh::Ready) && gh.lost() {
                    self.error(format!("PRs are hidden: {}", self.no_pr_panel(&repo)));
                }
                before != Some(gh)
            }
        }
    }

    /// Why the folder's last check has no answer, when it kept an earlier one (`gh_checked`).
    pub(super) fn gh_unanswered(&self, repo: &Path) -> Option<String> {
        self.gh_unanswered.contains(repo).then(|| {
            format!(
                "gh didn't answer the last check, so this is from before; {} r checks again",
                keys::prefix()
            )
        })
    }

    /// The GitHub account the project in `repo` names for its gh calls and sessions; None for gh's
    /// active account.
    pub fn github_login(&self, repo: &Path) -> Option<String> {
        self.projects.iter().find(|p| p.repo == repo)?.github_account.clone()
    }

    /// Whether the folder can show PRs. Not yet checked counts as ready, for fetches and worktrees:
    /// a failed fetch says otherwise. The PR panel waits for the check (`panels`).
    pub fn gh(&self, repo: &Path) -> github::Gh {
        self.github.get(repo).copied().unwrap_or(github::Gh::Ready)
    }

    /// Creates the ticket's pending worktree in the background; its session waits for it. The
    /// tracker fetch for the branch name fills the tracker panel too.
    pub(super) fn create_worktree(&mut self, p: usize, i: usize) {
        // Its last clone's final fetch first, which brings that clone's work to the branch the new
        // folder is made on (`prefix S`, or the ticket closed sandboxed and added again): a new
        // clone, or a worktree, never starts from the branch before it.
        #[cfg(target_os = "linux")]
        if self.clone_closing(&self.tickets[i].t) {
            return;
        }
        if self.sandboxed(&self.tickets[i].t) {
            #[cfg(target_os = "linux")]
            return self.create_clone(p, i);
            #[cfg(not(target_os = "linux"))]
            {
                let pending = self.tickets[i].t.pending_worktree.get_or_insert_default();
                pending.error = Some(format!(
                    "sandboxed sessions are Linux only for now: {} S restarts it normally",
                    crate::keys::prefix()
                ));
                return;
            }
        }
        // Not on what a sandboxed session committed before the user has said yes, in its pane
        // (`App::looked`): git runs the repository's hooks on the files it checks out.
        // Asked at every try, not only as the ticket was added: a session may have worked there
        // since, while this one waited for a retry, say.
        let pending = self.tickets[i].t.pending_worktree.get_or_insert_default();
        if pending.review {
            return;
        }
        if !std::mem::take(&mut pending.looked) && self.clone_worked(&self.tickets[i].t) {
            self.tickets[i].t.pending_worktree.get_or_insert_default().review = true;
            self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
            return self.save();
        }
        let access = self.access(&self.tickets[i].t);
        let later = match access {
            Access::Reading => self.trackers.access_later(&self.config, &self.projects[p]),
            _ => None,
        };
        self.creations += 1;
        let n = self.creations;
        self.fetches += 1;
        let fetch = self.fetches;
        let tv = &mut self.tickets[i];
        tv.creating = true;
        tv.creation_id = n;
        let prefs = &self.projects[p].worktrees;
        let provider = self.projects[p].tracker.as_ref().map(|t| t.provider);
        let (key, repo, tx) = (tv.t.key.clone(), tv.t.repo.clone(), self.tx.clone());
        let format = prefs.branch_format().to_string();
        // Saved below, before git can run: git runs in its own process group, so a quit doesn't
        // stop it, and the next try finds the worktree it finished.
        let pending = tv.t.pending_worktree.get_or_insert_default();
        let folder = (pending.folder.clone())
            .unwrap_or_else(|| worktree::folder_path(prefs.folder_format(), &repo, &key));
        let fixed_branch = pending.branch.clone();
        let (set_ref, adopt) = (pending.set_ref.clone(), pending.adopt);
        let base = pending.base.clone();
        let ours = pending.making.as_ref().is_some_and(|f| worktree::same_path(f, &folder));
        pending.making = Some(folder.clone());
        let started = match &access {
            Access::Client(c) if c.remote() => {
                tv.jira.start(fetch);
                true
            }
            // With the token still being read there may be no fetch, so no spinner; and a fetch
            // in flight keeps its claim, since its reply is what clears `loading`.
            _ if !tv.jira.loading => {
                tv.jira.expect(fetch);
                false
            }
            _ => false,
        };
        self.save();
        let report = self.reporter();
        let thread = std::thread::spawn(store::job(move || {
            let mut fetched = false;
            // No toast of its own: the failed worktree's says it (`drain_messages`).
            let res = report.caught(|| {
                let issue = match later.map_or(access, |f| f()) {
                    Access::Client(client) => Some(
                        report
                            .reported(&format!("fetching {key}"), || {
                                client.fetch(&key, Text::Plain)
                            })
                            .and_then(|r| r.map_err(FetchError::repeated)),
                    ),
                    _ => None,
                };
                let (title, tracker_branch) = match &issue {
                    Some(Ok(i)) => (i.summary.clone(), i.branch.clone()),
                    _ => Default::default(),
                };
                if let Some(res) = issue {
                    let _ = tx.send(Msg::Jira(fetch, (repo.clone(), key.clone()), res));
                    fetched = true;
                }
                let branch = fixed_branch.unwrap_or_else(|| {
                    worktree::branch_name(&format, provider, &key, &title, &tracker_branch)
                });
                let base = base.as_ref().map(|b| b.branch.as_str());
                let made = worktree::create(&repo, &folder, &branch, base, ours);
                made.map(|mut c| {
                    c.branch_made |=
                        worktree::still_ours(&repo, &c.branch, set_ref.as_deref(), adopt);
                    c
                })
            });
            // A panic before the fetch replied would leave its spinner on.
            if let Err(e) = &res
                && started
                && !fetched
            {
                let _ = tx.send(Msg::Jira(fetch, (repo.clone(), key.clone()), Err(e.clone())));
            }
            let _ = tx.send(Msg::Worktree(n, (repo, key), res.and_then(|r| r), base));
        }));
        self.tickets[i].creation = Some(thread);
    }

    /// Starts creating the worktrees still pending: asked for before taskman last quit, or retried
    /// after a failure.
    pub(super) fn resume_worktrees(&mut self) {
        for i in 0..self.tickets.len() {
            let tv = &self.tickets[i];
            if tv.creating || tv.t.pending_worktree.as_ref().is_none_or(|w| w.error.is_some()) {
                continue;
            }
            match self.project_of(&tv.t) {
                Some(p) => self.create_worktree(p, i),
                None => {
                    let w = self.tickets[i].t.pending_worktree.get_or_insert_default();
                    w.error = Some("its project is gone".into());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::ago;

    /// A PR lookup takes no worktree for a clone ticket, nor one in a clone's folder for an
    /// ordinary ticket, which would move its folder and branch there.
    #[test]
    fn a_lookup_takes_no_worktree_in_a_clone() {
        let record = crate::clone::tests::record(crate::clone::Stage::Ready);
        let worktree = |path: &str, branch: &str| github::Worktree {
            path: path.into(),
            branch: Some(branch.into()),
            locked: None,
        };
        let list =
            [worktree("/work/clones/ENG-52", "eng-7-spike"), worktree("/work/eng-8", "eng-8")];
        let wanted = |key: &str, own_branch: bool| github::Wanted {
            key: key.into(),
            branch: None,
            closes: None,
            shown: None,
            own_branch,
            taken: Vec::new(),
        };
        let wanted = [wanted("ENG-7", false), wanted("ENG-8", false), wanted("ENG-8", true)];
        let eng8 = Some(("/work/eng-8".into(), "eng-8".to_string()));
        assert_eq!(picked(&list, &wanted, &[record]), [None, eng8.clone(), None]);
        let ordinary = picked(&list, &wanted, &[]);
        assert_eq!(ordinary[0], Some(("/work/clones/ENG-52".into(), "eng-7-spike".to_string())));
        assert_eq!(ordinary[1..], [eng8, None]);
        // Nor one in the folder of another open ticket, whose branch's PR it would take too.
        let mut wanted = wanted;
        wanted[1].taken = vec!["/work/eng-8".into()];
        assert_eq!(picked(&list, &wanted, &[])[1], None);
    }

    #[test]
    fn refreshes_remote_data_when_due_and_keeps_the_last_good_value() {
        let minute = Duration::from_secs(60);
        let mut r: Remote<u32> = Remote::new();
        assert!(r.due(minute), "never fetched");
        r.start(1);
        assert!(
            r.loading && r.loud,
            "the first load shows a spinner: there's nothing else to show"
        );
        assert!(!r.due(Duration::ZERO), "not while a fetch runs");
        r.finish(Ok(1));
        assert_eq!((r.data, r.error.as_deref(), r.loading), (Some(1), None, false));
        assert!(!r.due(minute) && r.due(Duration::ZERO));
        // Routine refreshes stay quiet, and a failed one keeps the value and says why.
        r.start(2);
        assert!(!r.loud);
        r.finish(Err("offline".into()));
        assert_eq!((r.data, r.error.as_deref()), (Some(1), Some("offline")));
        // Asked for, it's due at once; a loud request shows a spinner, once.
        r.request(false);
        assert!(r.due(minute));
        r.request(true);
        r.start(3);
        assert!(r.loud);
        r.finish(Ok(2));
        assert_eq!((r.data, r.error.as_deref()), (Some(2), None));
        r.start(4);
        assert!(!r.loud);
        r.finish(Ok(2));
        // Switching to a ticket refreshes only data older than asked.
        r.request_if_older_than(minute, true);
        assert!(!r.due(minute));
        r.fetched_at = ago(120.0);
        r.request_if_older_than(minute, true);
        assert!(r.due(minute));
    }

    #[test]
    fn looks_up_a_repositorys_prs_together() {
        let mut app = crate::app::test_support::acme_app();
        let acme = PathBuf::from("/src/acme");
        let i = |app: &App, key: &str| app.tickets.iter().position(|tv| tv.t.key == key).unwrap();
        let (eng52, eng53, eng61, eng70) =
            (i(&app, "ENG-52"), i(&app, "ENG-53"), i(&app, "ENG-61"), i(&app, "ENG-70"));
        assert_eq!(app.sel, eng52);
        // Never looked up: every ticket at once, and no agent.
        assert_eq!(app.due_lookups(), [(acme.clone(), vec![eng52, eng53, eng61, eng70])]);
        let looked =
            |app: &mut App, i: usize, secs: f32| app.tickets[i].pr.last_attempt = ago(secs);
        for t in [eng53, eng61, eng70] {
            looked(&mut app, t, 10.0);
        }
        looked(&mut app, eng52, 5.0);
        assert!(app.due_lookups().is_empty());
        // The selected ticket is due after 20 s; others join it from 45 s, three quarters of
        // their minute, so they fall back in step.
        looked(&mut app, eng52, 25.0);
        assert_eq!(app.due_lookups(), [(acme.clone(), vec![eng52])]);
        looked(&mut app, eng61, 50.0);
        assert_eq!(app.due_lookups(), [(acme.clone(), vec![eng52, eng61])]);
        // A background ticket that's due takes the selected one along from 15 s.
        looked(&mut app, eng52, 16.0);
        looked(&mut app, eng61, 61.0);
        assert_eq!(app.due_lookups(), [(acme.clone(), vec![eng52, eng61])]);
        looked(&mut app, eng52, 5.0);
        assert_eq!(app.due_lookups(), [(acme.clone(), vec![eng61])]);
        // Not while one is in flight, nor while gh can't answer.
        app.tickets[eng61].pr.start(1);
        assert!(app.due_lookups().is_empty());
        app.tickets[eng53].pr.request(false);
        app.github.insert(acme, github::Gh::LoggedOut);
        assert!(app.due_lookups().is_empty());
    }

    /// Marks a check of `/src/acme` as started `secs` ago; its thread's hold on it.
    fn checked(app: &mut App, secs: f32) -> Arc<()> {
        let running = Arc::new(());
        let check =
            GhCheck { started: ago(secs).unwrap(), running: running.clone(), hosts: Some(vec![]) };
        app.gh_checks.insert("/src/acme".into(), check);
        running
    }

    #[test]
    fn looks_for_a_remote_while_the_selected_tickets_project_has_none() {
        use github::Gh;
        let mut app = crate::app::test_support::acme_app();
        let acme = PathBuf::from("/src/acme");
        drop(checked(&mut app, 61.0));
        // Only for the answers a new remote changes: the others are gh's.
        for (gh, looks) in [
            (Gh::NoRemote, true),
            (Gh::NotGit, true),
            (Gh::Ready, false),
            (Gh::Missing, false),
            (Gh::LoggedOut, false),
            (Gh::Unanswered, false),
            (Gh::NotAccount, false),
            (Gh::TooOld, false),
        ] {
            app.github.insert(acme.clone(), gh);
            assert_eq!(app.remote_look_due().is_some(), looks, "{gh:?}");
        }
        // Not before the first check answers.
        app.github.remove(&acme);
        assert_eq!(app.remote_look_due(), None);
        // Once a minute, and not while the last check hangs.
        app.github.insert(acme.clone(), Gh::NoRemote);
        drop(checked(&mut app, 50.0));
        assert_eq!(app.remote_look_due(), None);
        let running = checked(&mut app, 300.0);
        assert_eq!(app.remote_look_due(), None);
        drop(running);
        assert_eq!(app.remote_look_due(), Some(acme));
        // Not for an agent, whose panels are the board's.
        app.sel = app.tickets.iter().position(|tv| tv.t.agent.is_some()).unwrap();
        assert_eq!(app.remote_look_due(), None);
    }

    #[test]
    fn a_remote_that_appears_shows_the_pr_panel_and_ends_the_looking() {
        use github::Gh;
        let mut app = crate::app::test_support::acme_app();
        let acme = PathBuf::from("/src/acme");
        let github = || Some(vec!["github.com".to_string()]);
        app.github.insert(acme.clone(), Gh::NoRemote);
        drop(checked(&mut app, 61.0));
        assert!(!app.panels().1 && app.remote_look_due().is_some());
        app.tx.send(Msg::Gh(acme.clone(), None, github(), Gh::Ready)).unwrap();
        app.drain_messages();
        assert!(app.panels().1);
        assert_eq!(app.remote_look_due(), None);
        assert_eq!(app.gh_checks[&acme].hosts, github());
        // The remote goes, as a PR fetch finds: the same one added again is new.
        app.tickets[app.sel].pr.start(1);
        let id = (acme.clone(), "ENG-52".to_string());
        let gone = Box::new(Err(github::NO_REMOTE.to_string()));
        app.tx.send(Msg::Pr(1, id, gone, None)).unwrap();
        app.drain_messages();
        assert_eq!(app.remote_look_due(), Some(acme.clone()));
        assert!(new_hosts(&github(), &app.gh_checks[&acme].hosts));
    }

    #[test]
    fn a_gh_that_doesnt_answer_for_a_new_remote_says_so() {
        use github::Gh;
        let acme = PathBuf::from("/src/acme");
        let hosts = |h: &str| Some(vec![h.to_string()]);
        // What was known and the hosts it went by, those gh now doesn't answer for, and what's
        // known then.
        for (was, known, now, then) in [
            (Gh::NoRemote, Some(vec![]), "github.com", Gh::Unanswered),
            (Gh::NotGit, None, "github.com", Gh::Unanswered),
            // The same remotes, or the first check since the start: the answer stands.
            (Gh::NoRemote, hosts("gitlab.com"), "gitlab.com", Gh::NoRemote),
            (Gh::NoRemote, None, "gitlab.com", Gh::NoRemote),
            (Gh::Ready, hosts("github.com"), "github.example.com", Gh::Ready),
        ] {
            let mut app = crate::app::test_support::acme_app();
            app.github.insert(acme.clone(), was);
            drop(checked(&mut app, 61.0));
            app.gh_checks.get_mut(&acme).unwrap().hosts = known;
            app.tx.send(Msg::Gh(acme.clone(), None, hosts(now), Gh::Unanswered)).unwrap();
            app.drain_messages();
            assert_eq!(app.gh(&acme), then, "{was:?}, {now}");
            // Never asked again on the timer, for the remotes it didn't answer for.
            assert!(!new_hosts(&hosts(now), &app.gh_checks[&acme].hosts));
            if then == Gh::Unanswered {
                assert_eq!(app.remote_look_due(), None);
            }
        }
    }

    #[test]
    fn asks_gh_again_only_for_new_hosts() {
        let hosts = |h: &[&str]| Some(h.iter().map(|h| h.to_string()).collect::<Vec<_>>());
        let gitlab = hosts(&["gitlab.com"]);
        assert!(!new_hosts(&gitlab, &gitlab), "a remote gh has answered for");
        assert!(!new_hosts(&hosts(&[]), &hosts(&[])), "still no remote");
        assert!(!new_hosts(&None, &None), "still no repository");
        assert!(!new_hosts(&None, &gitlab), "git failed");
        assert!(new_hosts(&hosts(&["github.com"]), &hosts(&[])));
        assert!(new_hosts(&hosts(&["github.com", "gitlab.com"]), &gitlab));
        assert!(new_hosts(&hosts(&["github.com"]), &None), "git init and a push at once");
    }

    #[test]
    fn fetches_the_details_of_the_selected_ticket_and_of_refreshes_someone_waits_on() {
        assert!(keeps_details(false, false), "a routine refresh in the background");
        assert!(!keeps_details(true, false), "the selected ticket's");
        assert!(!keeps_details(false, true), "ctrl+a r, or the hook's after a push");
    }

    #[test]
    fn takes_only_the_latest_fetches_reply() {
        let mut r: Remote<u32> = Remote::new();
        assert!(!r.expects(1), "nothing started: no reply is wanted");
        r.start(1);
        assert!(r.expects(1));
        // Another fetch started over it (a close's lookup, say): the first's reply is stale.
        r.start(2);
        assert!(!r.expects(1) && r.expects(2));
        // A fetch that may never report is expected without a spinner.
        r.finish(Ok(1));
        r.expect(3);
        assert!(!r.loading && r.expects(3) && !r.expects(2));
        // Reset (the tracker changed), nothing from before is wanted.
        r = Remote::new();
        assert!(!r.expects(3));
    }
}
