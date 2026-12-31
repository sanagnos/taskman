//! Persisted state (projects, tickets, UI preferences), the accounts config, and status file paths.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What each provider does differently is in `tracker.rs`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Jira,
    Linear,
    /// Markdown files in a folder of the project (`local.rs`); needs no account.
    Local,
    /// The issues of the project's GitHub repository, through `gh` (`github_issues.rs`); needs no
    /// account.
    Github,
}

/// Where a project's tickets live.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(from = "SavedTracker", into = "SavedTracker")]
pub struct Tracker {
    pub provider: Provider,
    /// Jira: the site's base URL (`https://example.atlassian.net`). Linear: the workspace slug.
    /// GitHub Issues: the repository, `acme/web` (`host/acme/web` off github.com), read from the
    /// project's remotes when it's saved. Empty for Local files.
    pub site: String,
    /// Local files: the board's folder in the project, like `workplan`.
    pub folder: Option<String>,
    /// Ticket prefix (Jira project key or Linear team key), used only to complete bare ticket
    /// numbers: with `ENG`, typing `52` adds `ENG-52`.
    pub key: String,
    /// The account this project uses (`Account::id`). None picks one by site, or the provider's
    /// only account.
    pub account: Option<String>,
    pub extra: Extra,
}

/// A tracker as tickets.json holds it. Builds before `folder` kept a Local files board's folder in
/// `site`, and still read it from there: so it is read from `site` when `folder` is missing,
/// and written to both.
#[derive(Serialize, Deserialize)]
struct SavedTracker {
    provider: Provider,
    site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    #[serde(default)]
    key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    #[serde(flatten)]
    extra: Extra,
}

impl From<SavedTracker> for Tracker {
    fn from(s: SavedTracker) -> Self {
        let (site, folder) = match s.provider {
            Provider::Local => (String::new(), s.folder.or(Some(s.site))),
            _ => (s.site, s.folder),
        };
        let (key, account, extra) = (s.key, s.account, s.extra);
        Tracker { provider: s.provider, site, folder, key, account, extra }
    }
}

impl From<Tracker> for SavedTracker {
    fn from(t: Tracker) -> Self {
        // A board without a folder is in the default one (`Tracker::board`); saved as "" it would
        // load as the project folder itself.
        let folder = match t.provider {
            Provider::Local => t.folder.or_else(|| Some(crate::local::FOLDER.into())),
            _ => t.folder,
        };
        let site = match (t.provider, &folder) {
            (Provider::Local, Some(folder)) => folder.clone(),
            _ => t.site,
        };
        let (key, account, extra) = (t.key, t.account, t.extra);
        SavedTracker { provider: t.provider, site, folder, key, account, extra }
    }
}

/// One repository and its tracker. Tickets belong to the project whose repo they share.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Project {
    pub name: String,
    /// Main checkout.
    pub repo: PathBuf,
    #[serde(default)]
    pub tracker: Option<Tracker>,
    #[serde(default)]
    pub collapsed: bool,
    /// The chats of the agents closed in this project, the last closed at the end, for the Add form
    /// to resume. A name can have several: a new agent may take a closed one's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_agents: Vec<ClosedAgent>,
    /// Keys of the tickets closed lately, newest last (`Project::note_closed`): `taskman events`
    /// still tells what was noted of them before they closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_tickets: Vec<String>,
    #[serde(default, skip_serializing_if = "WorktreePrefs::is_default")]
    pub worktrees: WorktreePrefs,
    /// The gh account its GitHub calls and sessions use, by login (`gh_auth`); None for gh's
    /// active account. The host is each call's own: the remote's, or GitHub Issues' repository's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_account: Option<String>,
    /// New sessions run sandboxed by default: the Add form's and `taskman add`'s choice for each
    /// ticket and agent (`Ticket::sandboxed`), which decides, so changing it changes no session.
    /// Saved as `sandboxed`, never `sandbox`, which an earlier development build wrote
    /// (`old_sandbox_state`); a state with it on is written in format 3 (`Format::of`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sandboxed: bool,
    /// Folders its sandboxed sessions may also read ("Also readable"), as typed (`~/path` or
    /// `/path`); judged as each starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_readable: Vec<String>,
    /// Hosts its sandboxed sessions may also reach ("Also reachable"), exact names with a port if
    /// given (`sandbox::host`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_hosts: Vec<String>,
    /// The links in Claude Code's folder the user has kept as theirs, asked as Sandbox was turned
    /// on or as a session was chosen sandboxed (`App::answer_offer`), each by its name and what it
    /// says (`sandbox::offer`): its sandboxed starts mount those where they lead, and refuse at any
    /// other (`cage::config_layout`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_links: Vec<(String, String)>,
    /// Whether its sessions and the user can leave each other posts (`posts`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub message_board: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Project {
    /// How many closed tickets' keys are kept: far more than close between two of an agent's turns.
    const CLOSED_KEPT: usize = 100;

    /// Notes that ticket `key` closed, forgetting the oldest past `CLOSED_KEPT`.
    pub fn note_closed(&mut self, key: &str) {
        self.closed_tickets.retain(|k| k != key);
        self.closed_tickets.push(key.to_string());
        let over = self.closed_tickets.len().saturating_sub(Self::CLOSED_KEPT);
        self.closed_tickets.drain(..over);
    }

    /// Whether conversation `sid` is one a closed agent left.
    pub fn closed_chat(&self, sid: &str) -> bool {
        self.closed_agents.iter().any(|c| c.session_id == sid)
    }

    /// Why a ticket can't be added to a project without a tracker.
    pub fn agents_only(&self) -> String {
        format!(
            "{} has no tracker, so it has agents only; connect a tracker (Jira, Linear, Local files or GitHub Issues) in its settings in taskman ({} ,) to add tickets",
            crate::untrusted::line(&self.name),
            crate::keys::prefix()
        )
    }
}

/// How tickets added to a project get their worktrees. Every field defaults, so projects saved
/// before these settings existed behave the same.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct WorktreePrefs {
    /// Whether the Add form creates one by default. None: yes. A project whose workflow makes its
    /// own worktrees saves `Some(false)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<bool>,
    /// Branch name format (see `worktree::branch_name`); None is `{tracker}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Inside the main checkout, in `.claude/worktrees/`, like `claude --worktree`; else beside it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inside: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

impl WorktreePrefs {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the Add form creates a worktree for new tickets by default.
    pub fn creates(&self) -> bool {
        self.create.unwrap_or(true)
    }

    pub fn branch_format(&self) -> &str {
        self.branch.as_deref().unwrap_or(crate::worktree::TRACKER)
    }

    pub fn folder_format(&self) -> &str {
        if self.inside { crate::worktree::INSIDE } else { crate::worktree::BESIDE }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ClosedAgent {
    pub name: String,
    /// Empty in a record of an older taskman's, of an agent closed before its session reported
    /// one: there's no chat to resume.
    #[serde(default)]
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Cli::is_default")]
    pub cli: Cli,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// A fork's `Ticket::prompt_snapshot_off`, which its conversation still needs when resumed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_snapshot_off: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

impl ClosedAgent {
    /// Whether this is the chat `cli` keeps as `session_id`.
    pub fn is_chat(&self, cli: Cli, session_id: &str) -> bool {
        self.cli == cli && self.session_id == session_id
    }
}

/// The coding CLI a session runs. What each does differently is in `coding_cli.rs`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Cli {
    #[default]
    Claude,
    Codex,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Ticket {
    pub key: String,
    /// Main checkout of the repository the ticket's work happens in; names its project.
    pub repo: PathBuf,
    /// Where the session runs: the ticket's worktree if one existed when the
    /// ticket was added, otherwise the main checkout.
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Cli::is_default")]
    pub cli: Cli,
    /// Branch the ticket's PR is opened from, once known.
    #[serde(default)]
    pub branch: Option<String>,
    /// Last session id reported by the hooks, used to resume after a restart.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Jira comment ids already seen. None until the first fetch, which marks everything as seen.
    #[serde(default)]
    pub seen_jira: Option<Vec<String>>,
    /// PR comment and review ids already seen, prefixed `c:` and `r:`.
    #[serde(default)]
    pub seen_gh: Option<Vec<String>>,
    /// Set for a project agent: a session with no ticket, named this. Its `key` is then the
    /// session's name, `<project>-<agent>` as the project was named when the agent was added
    /// (`agent_key`), so find an agent by this (`Ticket::is_agent`), not by its key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// An agent's standing instruction, appended to its brief at every session start (not sent
    /// as a message): what it's for, like "test PRs against their tickets".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// A title for the ticket's card in place of the tracker's (`TicketView::title`), set with
    /// `prefix e` or `taskman title`, and cleaned on the way in (`ticket::clean_label`). A
    /// snapshot: it doesn't follow the tracker. Stays in taskman: never sent to the tracker, and
    /// kept out of briefs, branches and `taskman status`, as a session may have written it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// taskman created the worktree in `cwd`, so closing the ticket may offer to remove it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub created_worktree: bool,
    /// The ticket this one stacks on: its worktree started from that ticket's branch, and its PR
    /// targets it until the base merges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<Base>,
    /// A worktree asked for and not made yet. The session waits for it, across restarts, until
    /// it's made or the user chooses the main checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_worktree: Option<PendingWorktree>,
    /// An agent forked from another session that has no saved conversation of its own yet: it
    /// starts as a fork of that one until its hooks report its own id and that conversation's
    /// transcript is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<Fork>,
    /// The id of the record of this ticket's sandboxed clone (`clone::Record`), which the ticket
    /// points at, never at a path.
    #[serde(default, rename = "clone", skip_serializing_if = "Option::is_none")]
    pub clone_id: Option<String>,
    /// A fork whose CLI records its system prompt (Claude's `--system-prompt-snapshot`): its
    /// history carries the source's record, which every resume would send again in place of its
    /// own brief, so each of its starts turns recording off (`Cli::no_prompt_snapshot`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_snapshot_off: bool,
    /// Its session runs sandboxed, in a clone of its own (`clone_id`, once made): chosen when it
    /// was added, from its project's default (`Project::sandboxed`), and changed only by a restart
    /// the other way. A state written before the choice existed (format 2 or older) has none, and
    /// takes its project's setting as it was then (`load`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sandboxed: bool,
    /// The branch taskman made for it: new, for its worktree, or one a clone of its had made or
    /// taken over. A clone `prefix S` makes on it takes it over too (`Ticket::branch_is_ours`),
    /// as long as it's still `branch`; any other branch is the user's, which a clone's imports
    /// never move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_branch: Option<String>,
    /// Its folder may have what a sandboxed session committed, and the user hasn't said yes to
    /// that yet (`App::clone_worked`): its session doesn't start until they do, once its pane has
    /// said why (`App::looked`), so nothing from it runs on the host before. For a worktree still
    /// to make, see `PendingWorktree::review`. Saved, so a restart of taskman, an agent or a wake
    /// doesn't start it either. Going sandboxed again clears it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Where a forked agent's conversation comes from (`Ticket::fork`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Fork {
    /// The source's conversation id. The fork's start copies that conversation as it is then, so
    /// a start after a quit, before the fork had one of its own, copies it again.
    pub from: String,
    /// The source's session name, which the fork's first message says it no longer is.
    pub source: String,
    /// The source's worktree and branch, when it ran in one: the fork's history says it works
    /// there, so its first message leaves them to the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A ticket's worktree still to make: the base it starts from, and why the last try failed.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct PendingWorktree {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<Base>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The folder taskman is making the worktree in, saved before git runs: one found there at
    /// the next try, after a quit that cut this one short, is still taskman's to remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub making: Option<PathBuf>,
    /// Where to make it and on which branch, in place of the project's settings: a worktree
    /// removed outside taskman is made again where it was, on its own branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// `branch` is taskman's for the ticket (`Ticket::branch_is_ours`): a clone made on it takes
    /// it over (`Record::adopted`), and a worktree made on it keeps that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adopt: bool,
    /// It would be made on what a sandboxed session committed (`App::clone_worked`): not until
    /// the user has said yes in its pane (`App::looked`), as `git worktree add` runs the
    /// repository's hooks on the files it checks out. Its session then starts with no other hold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review: bool,
    /// The user just said that yes, for the next try only: one after it asks again if a sandboxed
    /// session has worked there since (`App::create_worktree`).
    #[serde(skip)]
    pub looked: bool,
    /// The `set` ref of the clone it comes from: when it's there, `branch` is taskman's only
    /// while it's still where that says (`worktree::still_ours`), whatever `adopt` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_ref: Option<String>,
    /// The ticket's last clone's final fetch didn't move `branch` (the user moved it, say): where
    /// its commits are, said when the folder is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A stacked ticket's base. The branch is kept as well as the key: the base ticket is often
/// closed once it merges, and the brief and the merge hint still name its branch.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Base {
    pub key: String,
    pub branch: String,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A branch a sandboxed session worked on in a clone, for ticket `key` of the project at `repo`,
/// whose commits the user hasn't said yes to running on the host (`App::clone_worked`,
/// `App::looked`). Kept apart from the clone's record, which goes when its kept folder is deleted,
/// and from the project, which can be deleted and added again.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Worked {
    pub repo: PathBuf,
    pub key: String,
    pub branch: String,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Worked {
    /// What clone `r`'s session may have committed.
    pub fn of(r: &crate::clone::Record) -> Worked {
        Worked {
            repo: r.owner.repo.clone(),
            key: r.owner.key.clone(),
            branch: r.branch.clone(),
            extra: Extra::new(),
        }
    }
}

impl Ticket {
    /// Whether its session, or its worktree, waits for the user to say yes to what a sandboxed
    /// session committed (`review`, `PendingWorktree::review`).
    pub fn held(&self) -> bool {
        self.review || self.pending_worktree.as_ref().is_some_and(|w| w.review)
    }

    /// Whether its branch is the one taskman made for it (`made_branch`).
    pub fn branch_is_ours(&self) -> bool {
        self.made_branch.is_some() && self.made_branch == self.branch
    }

    /// What the sidebar and headers call it: the agent's name or the ticket key.
    pub fn display(&self) -> &str {
        self.agent.as_deref().unwrap_or(&self.key)
    }

    /// Whether this is `key` in the project whose main checkout is `repo`. A key is unique only
    /// within its project: every Local files board can have WP-1, and Jira and Linear keys repeat
    /// across sites and workspaces.
    pub fn is(&self, repo: &Path, key: &str) -> bool {
        self.repo == repo && self.key == key
    }

    /// Whether this is the agent called `name` in the project whose main checkout is `repo`. By
    /// its name, not its key: renaming a project rewrites no keys.
    pub fn is_agent(&self, repo: &Path, name: &str) -> bool {
        self.repo == repo && self.agent.as_deref().is_some_and(|a| slug(a) == slug(name))
    }
}

/// The folders the open `tickets` other than ticket `key` of the project at `repo` work in, or have
/// a worktree being made in: never where that one's goes. Main checkouts aren't among them, which
/// tickets share, nor a folder the ticket itself works in.
pub fn taken<'a>(
    tickets: impl Iterator<Item = &'a Ticket>,
    repo: &Path,
    key: &str,
) -> Vec<PathBuf> {
    let (mut own, mut taken) = (None, Vec::new());
    for t in tickets {
        if t.is(repo, key) {
            own = Some(&t.cwd);
        } else if t.cwd != t.repo {
            taken.push(t.cwd.clone());
        } else if let Some(w) = &t.pending_worktree {
            taken.extend(w.making.clone());
        }
    }
    taken.retain(|f| own.is_none_or(|own| !crate::worktree::same_path(own, f)));
    taken
}

/// The key of an agent being added to, or renamed in, project `project`: `<project>-<name>`.
/// Only for that: an agent added before its project was renamed keeps the key it had, so a
/// lookup goes by name (`find_agent`).
pub fn agent_key(project: &str, name: &str) -> String {
    format!("{}-{}", slug(project), slug(name))
}

/// The agent called `name` in the project whose main checkout is `repo`.
pub fn find_agent<'a>(tickets: &'a [Ticket], repo: &Path, name: &str) -> Option<&'a Ticket> {
    tickets.iter().find(|t| t.is_agent(repo, name))
}

/// The name a session gets (`--name`), which other sessions message it by: its key, or
/// `<project>/<key>` while another project has a ticket or agent with the same key, or
/// `<project>-<id>/<key>` while the other project's name slugs the same too ("alpha web" and
/// "alpha-web"); the id is the start of the folder's hash in `project_id`, so it never changes.
/// Decided as the session starts, so one started before the other keeps the plain key until it
/// restarts. `running` holds the names of the other sessions running now: one of them can have a
/// name this would give (its project was renamed since), and two sessions never share a name.
pub fn session_name<'a>(
    t: &Ticket,
    projects: &[Project],
    all: impl IntoIterator<Item = &'a Ticket>,
    running: &[&str],
) -> String {
    let others: Vec<&Path> = all
        .into_iter()
        .filter(|o| o.repo != t.repo && o.key.eq_ignore_ascii_case(&t.key))
        .map(|o| o.repo.as_path())
        .collect();
    // The project's name (its folder's once it's gone), with `id` digits of the hash.
    let label = |repo: &Path, id: usize| {
        let name = projects
            .iter()
            .find(|p| p.repo == repo)
            .map(|p| slug(&p.name))
            .filter(|s| !s.is_empty());
        match name.unwrap_or_else(|| slug(&project_name(repo))) {
            name if name.is_empty() => repo_hash(repo),
            name if id == 0 => name,
            name => format!("{name}-{}", &repo_hash(repo)[..id]),
        }
    };
    let qualified = [0, 4, 8].map(|id| {
        let mine = label(&t.repo, id);
        let unique = id == 8 || !others.iter().any(|o| label(o, id).eq_ignore_ascii_case(&mine));
        unique.then(|| format!("{mine}/{}", t.key))
    });
    let free = |name: &String| !running.iter().any(|r| r.eq_ignore_ascii_case(name));
    std::iter::once(others.is_empty().then(|| t.key.clone()))
        .chain(qualified)
        .flatten()
        .find(free)
        .unwrap_or_else(|| format!("{}/{}", label(&t.repo, 8), t.key))
}

/// The ticket or agent of the session a command runs in, from its `TASKMAN_TICKET` (`key`) and
/// `TASKMAN_REPO` (`repo`). Sessions an older taskman started have only the key, which then names
/// a ticket only when one project has it.
pub fn session_ticket<'a>(
    tickets: &'a [Ticket],
    key: &str,
    repo: Option<&Path>,
) -> Option<&'a Ticket> {
    if let Some(repo) = repo {
        return tickets.iter().find(|t| t.is(repo, key));
    }
    let mut found = tickets.iter().filter(|t| t.key == key);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// The session a command runs in, when taskman started it: `TASKMAN_TICKET` and `TASKMAN_REPO`.
pub fn session_env() -> (Option<String>, Option<PathBuf>) {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    (
        var("TASKMAN_TICKET").and_then(|v| v.into_string().ok()),
        var("TASKMAN_REPO").map(PathBuf::from),
    )
}

/// Lowercase letters, digits and dashes, for session names.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Missing fields take their defaults, so a file saved before a field existed still loads.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct UiPrefs {
    pub sidebar_collapsed: bool,
    pub show_jira: bool,
    pub show_comments: bool,
    pub show_gh: bool,
    /// The Add form has explained what Codex sessions can't do; shown until one is added.
    pub codex_explained: bool,
    /// The tip that tmux or screen uses the same prefix has been shown, once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub prefix_tip_shown: bool,
    /// The tip on how to detach from the background service has been shown, once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub detach_tip_shown: bool,
    /// Whether each project's folder could show PRs when last checked (`github::probe`), by
    /// folder, so the first frame draws the PR panel without waiting for gh. Read into the app at
    /// start (`App::github`) and written from it at each save.
    #[serde(skip_serializing_if = "BTreeMap::is_empty", deserialize_with = "known_gh")]
    pub github: BTreeMap<PathBuf, crate::github::Gh>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// The saved readiness this build knows, without the rest: what a newer taskman saved there in a
/// form this one can't read is dropped rather than refused, as it's checked again at start.
fn known_gh<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<PathBuf, crate::github::Gh>, D::Error> {
    let serde_json::Value::Object(all) = serde_json::Value::deserialize(d)? else {
        return Ok(BTreeMap::new());
    };
    let known =
        all.into_iter().filter_map(|(k, v)| Some((k.into(), serde_json::from_value(v).ok()?)));
    Ok(known.collect())
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            sidebar_collapsed: false,
            show_jira: true,
            show_comments: true,
            show_gh: true,
            codex_explained: false,
            prefix_tip_shown: false,
            detach_tip_shown: false,
            github: BTreeMap::new(),
            extra: Extra::new(),
        }
    }
}

/// The newest format of tickets.json this build reads: a file of a newer format is refused
/// (`read_json`) rather than misread, and one with none is format 1. A new field doesn't raise it,
/// since builds that don't know a field keep it (`Extra`); a change older builds would misread
/// does. Format 3 is written only for a state that uses sandboxed sessions (`Format::of`), which
/// older builds must refuse rather than run a session unsandboxed: every other state is still
/// written in format 1, so the raise breaks only a downgrade after opting in. Format 2 was the same
/// before each ticket chose (`Ticket::sandboxed`): a build that read 3 as 2 would run a ticket
/// chosen sandboxed, in a project whose default isn't, unsandboxed until its clone was made.
pub const TICKETS_FORMAT: u64 = 3;

/// The first format in which each ticket says whether it's sandboxed (`Ticket::sandboxed`).
const CHOSEN_FORMAT: u64 = 3;

/// The same for config.json, which has a ceiling of its own: one file's raise lets this build read
/// no newer form of the other.
pub const CONFIG_FORMAT: u64 = 1;

/// A file `read_json` reads: the newest format of it this build reads, and what else in its text
/// it refuses before anything is read.
pub trait Stored: serde::de::DeserializeOwned + Default {
    const FORMAT: u64;
    fn refused(_text: &str) -> Option<String> {
        None
    }
}

impl Stored for Saved {
    const FORMAT: u64 = TICKETS_FORMAT;
    fn refused(text: &str) -> Option<String> {
        old_sandbox_state(text.as_bytes())
    }
}

impl Stored for Config {
    const FORMAT: u64 = CONFIG_FORMAT;
}

/// tickets.json's `format`: what the state needs (`Format::of`) rather than what the file said,
/// as `read_json` has refused a newer one and an older one was read into this build's shape.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format(u64);

impl Default for Format {
    fn default() -> Self {
        Format(1)
    }
}

impl Format {
    /// tickets.json's format for the state `saved`: 3 while any project is sandboxed by default,
    /// any ticket or agent is sandboxed or held for what a sandboxed session committed, any branch
    /// has such commits the user hasn't said yes to, or any clone has a record, else 1.
    pub fn of(saved: &Saved) -> Format {
        let used = !saved.clones.is_empty()
            || !saved.worked.is_empty()
            || saved.projects.iter().any(|p| p.sandboxed)
            || saved.tickets.iter().any(|t| t.sandboxed || t.held());
        Format(if used { CHOSEN_FORMAT } else { 1 })
    }
}

/// config.json's `format`, written as this build's `CONFIG_FORMAT` whatever the file said:
/// `read_json` has refused a newer one, and an older one was read into this build's shape.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ConfigFormat;

impl Serialize for ConfigFormat {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(CONFIG_FORMAT)
    }
}

impl<'de> Deserialize<'de> for ConfigFormat {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        u64::deserialize(d).map(|_| ConfigFormat)
    }
}

impl Serialize for Format {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(self.0)
    }
}

impl<'de> Deserialize<'de> for Format {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        u64::deserialize(d).map(Format)
    }
}

/// The fields of a saved struct this build doesn't know, kept as they were read and written back,
/// so a field a newer taskman added survives a save by this one. Every struct in tickets.json and
/// config.json has one; code that rebuilds a saved struct carries it over.
pub type Extra = serde_json::Map<String, serde_json::Value>;

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Saved {
    #[serde(default)]
    pub format: Format,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub tickets: Vec<Ticket>,
    #[serde(default)]
    pub selected: usize,
    #[serde(default)]
    pub ui: UiPrefs,
    /// Sandboxed sessions' clones (`clone::Record`), each owned by a ticket; any that can't be
    /// used are kept as written (`clone::Held`).
    #[serde(default, skip_serializing_if = "crate::clone::Records::is_empty")]
    pub clones: crate::clone::Records,
    /// Branches with what sandboxed sessions committed, until the user says yes to each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worked: Vec<Worked>,
    #[serde(flatten)]
    pub extra: Extra,
}

pub fn state_dir() -> PathBuf {
    if let Some(dir) = STATE.get() {
        return dir.clone();
    }
    #[cfg(test)]
    let base = scratch::dir();
    #[cfg(not(test))]
    let base = xdg("XDG_STATE_HOME").unwrap_or_else(|| home().join(".local/state"));
    base.join("taskman")
}

/// The state folder a command was given on its command line, which stands over the environment.
static STATE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Makes `dir` the state folder for the rest of the process, before anything asks for it.
pub fn set_state_dir(dir: PathBuf) {
    let _ = STATE.set(dir);
}

/// An XDG base folder from variable `var`. Empty or relative is unset, as the XDG spec says:
/// either would put taskman's folder in whatever folder it's run from.
fn xdg(var: &str) -> Option<PathBuf> {
    xdg_path(std::env::var_os(var))
}

fn xdg_path(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Where a worker thread's panic is written (see `set_panic_hook` in main.rs), for the messages
/// that point to it. Unit tests' state folder is a scratch folder, so they say the default, the
/// same wherever they run.
pub fn panics_log() -> String {
    if cfg!(test) {
        return "~/.local/state/taskman/panics.log".into();
    }
    tilde(&state_dir().join("panics.log"))
}

/// The state folder and config file of unit tests: a folder for each test, removed when it ends, so
/// no test reads or writes the user's, and tests running at once don't share owner locks or saved
/// state. A test runs on a thread of its own. The app's jobs run with their test's folder (`job`),
/// as they share the app's state folder; another thread a test spawns gets a folder of its own,
/// removed as the thread ends, or as the process exits for one still running then, which never
/// drops its thread's. A job that outlives its test and writes there makes the folder again,
/// unlisted: CI's check that the tests leave nothing in the temporary folder finds it, named
/// after the test.
#[cfg(test)]
pub mod scratch {
    use std::cell::RefCell;
    use std::ffi::{CStr, CString, OsStr, OsString};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            // Still listed for `at_exit` when a write under way kept it from going.
            let gone = remove(&self.0)
                .map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |()| true);
            if gone {
                live().retain(|d| *d != self.0);
            }
        }
    }

    /// The folders not yet removed, for `at_exit`.
    static LIVE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    fn live() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
        LIVE.lock().unwrap_or_else(|e| e.into_inner())
    }

    extern "C" fn at_exit() {
        for dir in live().iter() {
            let _ = remove(dir);
        }
    }

    /// Removes the folder `path` and all in it, each folder opened to its owner first: a test
    /// that fails before it opens up a folder it closed off (mode 000, as a kept clone is) leaves
    /// nothing behind. Walked by descriptor, each name in the folder it was read from, so a link
    /// is removed and never followed, even one that takes a folder's place meanwhile.
    pub fn remove(path: &Path) -> io::Result<()> {
        let parent = std::fs::File::open(path.parent().unwrap_or(Path::new("/")))?;
        let name = path.file_name().ok_or_else(|| io::Error::other("no folder name"))?;
        remove_at(parent.as_raw_fd(), name)
    }

    /// Removes `name` in `dir` (`remove`). One gone meanwhile, a child or itself, is as good as
    /// removed: only the folder's own NotFound says it's gone (`Dir`'s drop), and a child another
    /// thread of the test removed mustn't keep the folder.
    fn remove_at(dir: RawFd, name: &OsStr) -> io::Result<()> {
        match remove_walking(dir, name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    }

    thread_local! {
        /// A folder of this name is removed just as `remove` comes to open it up: as one another
        /// thread removes meanwhile.
        static GONE_MEANWHILE: RefCell<Option<OsString>> = const { RefCell::new(None) };
    }

    fn remove_walking(dir: RawFd, name: &OsStr) -> io::Result<()> {
        let c = CString::new(name.as_bytes())?;
        let failed = || Err(io::Error::last_os_error());
        // A file or a link goes as it is.
        // SAFETY: a descriptor that's open, and a NUL-terminated name that outlives the call.
        if unsafe { libc::unlinkat(dir, c.as_ptr(), 0) } == 0 {
            return Ok(());
        }
        match io::Error::last_os_error().raw_os_error() {
            // A folder: Linux says EISDIR, macOS EPERM.
            Some(libc::EISDIR | libc::EPERM) => {}
            Some(libc::ENOENT) => return Ok(()),
            _ => return failed(),
        }
        // `try_with`: this runs as the thread's own folder goes too, after this may have.
        if GONE_MEANWHILE.try_with(|g| g.borrow().as_deref() == Some(name)).unwrap_or(false) {
            // SAFETY: as above.
            unsafe { libc::unlinkat(dir, c.as_ptr(), libc::AT_REMOVEDIR) };
        }
        open_up(dir, &c)?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: as above.
        let fd = unsafe { libc::openat(dir, c.as_ptr(), flags) };
        if fd < 0 {
            return failed();
        }
        // SAFETY: a descriptor just opened, owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        for child in names(&fd)? {
            remove_at(fd.as_raw_fd(), &child)?;
        }
        // SAFETY: as above.
        if unsafe { libc::unlinkat(dir, c.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
            return failed();
        }
        Ok(())
    }

    /// Opens up the folder `name` in `dir` to its owner (0700), never through a link.
    fn open_up(dir: RawFd, name: &CStr) -> io::Result<()> {
        // SAFETY: a descriptor that's open, and a NUL-terminated name that outlives the call.
        if unsafe { libc::fchmodat(dir, name.as_ptr(), 0o700, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        // glibc before 2.32 has no fchmodat that follows no link: by the folder's descriptor.
        #[cfg(target_os = "linux")]
        if e.raw_os_error() == Some(libc::EOPNOTSUPP) {
            return open_up_by_descriptor(dir, name);
        }
        Err(e)
    }

    /// What glibc 2.32's fchmodat does without following a link: the folder opened by its path
    /// alone (a link refused), and changed through /proc's name for that descriptor.
    #[cfg(target_os = "linux")]
    fn open_up_by_descriptor(dir: RawFd, name: &CStr) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: a descriptor that's open, and a NUL-terminated name that outlives the call.
        let fd = unsafe { libc::openat(dir, name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a descriptor just opened, owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let at = format!("/proc/self/fd/{}", fd.as_raw_fd());
        std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o700))
    }

    /// The names in the open folder `fd`, but `.` and `..`.
    fn names(fd: &OwnedFd) -> io::Result<Vec<OsString>> {
        let own = fd.try_clone()?.into_raw_fd();
        // SAFETY: a descriptor of a folder, which the stream owns from here.
        let d = unsafe { libc::fdopendir(own) };
        if d.is_null() {
            // SAFETY: not taken by the stream, so still ours to close.
            unsafe { libc::close(own) };
            return Err(io::Error::last_os_error());
        }
        let mut names = Vec::new();
        loop {
            // SAFETY: a stream that's open; the entry is read before the next call.
            let entry = unsafe { libc::readdir(d) };
            if entry.is_null() {
                break;
            }
            // SAFETY: readdir's entry holds a NUL-terminated name.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                names.push(OsStr::from_bytes(name).to_os_string());
            }
        }
        // SAFETY: the stream, closed once.
        unsafe { libc::closedir(d) };
        Ok(names)
    }

    thread_local! {
        /// The folder of the thread that started this one's job (`lend`), used instead of one of
        /// its own.
        static LENT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        static DIR: Dir = {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            static AT_EXIT: std::sync::Once = std::sync::Once::new();
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = named(std::thread::current().name().unwrap_or("thread"));
            let dir = std::env::temp_dir()
                .join(format!("taskman-unit-{name}-{}-{n}", std::process::id()));
            // SAFETY: registers a function, which takes nothing and can't unwind, to run at exit.
            AT_EXIT.call_once(|| _ = unsafe { libc::atexit(at_exit) });
            live().push(dir.clone());
            Dir(dir)
        };
    }

    /// A thread's name as part of a folder's: libtest names a test's thread after the test, so a
    /// folder left behind says whose it was. Its end, which names the test, when it's long.
    fn named(thread: &str) -> String {
        let safe: Vec<char> = thread
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        safe[safe.len().saturating_sub(48)..].iter().collect()
    }

    pub fn dir() -> PathBuf {
        LENT.with(|l| l.borrow().clone()).unwrap_or_else(|| DIR.with(|d| d.0.clone()))
    }

    /// Makes `dir`, another thread's folder, this thread's; it's left for that thread to remove.
    pub fn lend(dir: PathBuf) {
        LENT.with(|l| *l.borrow_mut() = Some(dir));
    }

    /// The way a folder is opened up where glibc can't: by its descriptor, a link refused.
    #[cfg(target_os = "linux")]
    #[test]
    fn opens_up_a_folder_by_its_descriptor() {
        use std::os::unix::fs::PermissionsExt;
        let root = dir().join("open-up");
        let outside = dir().join("open-up-outside");
        std::fs::create_dir_all(root.join("shut")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::fs::set_permissions(root.join("shut"), PermissionsExt::from_mode(0o000)).unwrap();
        std::fs::set_permissions(&outside, PermissionsExt::from_mode(0o500)).unwrap();
        let parent = std::fs::File::open(&root).unwrap();
        let name = |n: &str| CString::new(n).unwrap();
        open_up_by_descriptor(parent.as_raw_fd(), &name("shut")).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root.join("shut")), 0o700);
        assert!(open_up_by_descriptor(parent.as_raw_fd(), &name("link")).is_err());
        assert_eq!(mode(&outside), 0o500, "the link was followed");
        std::fs::set_permissions(&outside, PermissionsExt::from_mode(0o700)).unwrap();
    }

    /// A folder in it that's gone as it's removed doesn't keep the rest: it's as good as removed.
    #[test]
    fn removes_a_folder_whose_child_goes_meanwhile() {
        let root = dir().join("going");
        std::fs::create_dir_all(root.join("a/gone")).unwrap();
        std::fs::write(root.join("a/f"), "f").unwrap();
        GONE_MEANWHILE.with(|g| *g.borrow_mut() = Some("gone".into()));
        let removed = remove(&root);
        GONE_MEANWHILE.with(|g| *g.borrow_mut() = None);
        removed.unwrap();
        assert!(!root.exists());
    }

    /// Closed-off folders go, and so do links, without what they lead to.
    #[test]
    fn removes_closed_off_folders_and_follows_no_link() {
        use std::os::unix::fs::PermissionsExt;
        let root = dir().join("remove");
        let outside = dir().join("outside");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("a/b/f"), "f").unwrap();
        std::fs::write(outside.join("kept"), "kept").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("a/link")).unwrap();
        let shut =
            |p: &Path| std::fs::set_permissions(p, PermissionsExt::from_mode(0o000)).unwrap();
        shut(&root.join("a/b"));
        shut(&root.join("a"));
        std::fs::set_permissions(&outside, PermissionsExt::from_mode(0o500)).unwrap();
        remove(&root).unwrap();
        assert!(!root.exists());
        assert!(outside.join("kept").exists());
        let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o500, "the link was followed");
        std::fs::set_permissions(&outside, PermissionsExt::from_mode(0o700)).unwrap();
    }
}

/// `f`, for a thread the app starts for a job. In unit tests it runs with the starting thread's
/// scratch folder, so the job sees the test's state, as it would the app's, and nothing it writes
/// outlives the test unless the job does. A thread that reaches the state folder or config goes
/// through `job`; a thread a job starts doesn't inherit the folder, so one that reaches them goes
/// through `job` too.
pub fn job<T>(f: impl FnOnce() -> T + Send + 'static) -> impl FnOnce() -> T + Send + 'static {
    #[cfg(test)]
    let f = {
        let dir = scratch::dir();
        move || {
            scratch::lend(dir);
            f()
        }
    };
    f
}

/// The user's home folder. Unit tests get a made-up one, so what they draw (`tilde`) doesn't depend
/// on where they run, and they never read the user's `~/.claude` or `~/.codex`.
pub fn home() -> PathBuf {
    if cfg!(test) {
        return PathBuf::from("/home/tester");
    }
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// A session's status file, which its hooks write and the TUI polls; the refresh signal files sit
/// beside it. In a folder per project, since a key is unique only within its project.
pub fn status_file(repo: &Path, key: &str) -> PathBuf {
    status_file_in(&status_dir(), repo, key)
}

/// Where `ctrl+a v` writes a session's history for `$EDITOR`, overwritten each time.
pub fn history_file(repo: &Path, key: &str) -> PathBuf {
    state_dir().join("history").join(project_id(repo)).join(format!("{}.txt", file_safe(key)))
}

pub fn status_dir() -> PathBuf {
    state_dir().join("status")
}

pub fn status_file_in(dir: &Path, repo: &Path, key: &str) -> PathBuf {
    dir.join(project_id(repo)).join(format!("{}.json", file_safe(key)))
}

/// Where older versions kept a session's status file, before a folder per project: by key alone.
/// Their sessions keep writing there after an update installs this binary, until the TUI restarts,
/// so readers fall back to it for a key that only one project has.
pub fn legacy_status_file(key: &str) -> PathBuf {
    legacy_status_file_in(&status_dir(), key)
}

pub fn legacy_status_file_in(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{}.json", file_safe(key)))
}

fn file_safe(key: &str) -> String {
    key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// The status folder's name for the project in `repo`: the folder's name, for whoever looks, and a
/// hash of its whole path, since two projects' folders can share a name. From the path rather than
/// the project's name, which can change while its sessions run.
pub fn project_id(repo: &Path) -> String {
    match slug(&project_name(repo)) {
        name if name.is_empty() => repo_hash(repo),
        name => format!("{name}-{}", repo_hash(repo)),
    }
}

/// Eight hex digits of a hash of the folder's whole path: stable, and different for two folders
/// with the same name.
fn repo_hash(repo: &Path) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(repo.as_os_str().as_encoded_bytes());
    hash[..4].iter().map(|b| format!("{b:02x}")).collect()
}

pub fn load() -> Result<Saved, String> {
    let path = state_dir().join("tickets.json");
    let mut saved: Saved = read_json(&path)?;
    (saved.clones.check()).map_err(|why| format!("couldn't read {}: {why}", tilde(&path)))?;
    chosen(&mut saved);
    Ok(saved)
}

/// Gives each ticket and agent of a state written before each chose (`Ticket::sandboxed`) the
/// choice it ran by then: sandboxed when it has a clone or its project was sandboxed, which ran
/// all its sessions so (agents were refused). And each branch its clones worked on is one the
/// user hasn't said yes to (`Saved::worked`). A state of format 3 or newer says both itself.
pub(crate) fn chosen(saved: &mut Saved) {
    if saved.format.0 >= CHOSEN_FORMAT {
        return;
    }
    let sandboxed: Vec<&Path> =
        saved.projects.iter().filter(|p| p.sandboxed).map(|p| p.repo.as_path()).collect();
    for t in &mut saved.tickets {
        t.sandboxed = t.clone_id.is_some() || sandboxed.contains(&t.repo.as_path());
    }
    use crate::clone::Stage;
    let ran =
        |r: &&crate::clone::Record| matches!(r.stage, Stage::Ready | Stage::Closing | Stage::Kept);
    saved.worked.extend(saved.clones.ok.iter().filter(ran).map(Worked::of));
}

/// What marks a state an earlier development build of sandboxed sessions wrote
/// (`old_sandbox_state`).
#[derive(Deserialize)]
struct DevMarks {
    #[serde(default)]
    clones_left: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    tickets: Vec<DevTicket>,
    #[serde(default)]
    projects: Vec<DevProject>,
}

#[derive(Deserialize)]
struct DevTicket {
    #[serde(default)]
    sandbox_clone: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct DevProject {
    #[serde(default)]
    sandbox: Option<serde::de::IgnoredAny>,
}

/// Why the saved state `text` is one a development build of sandboxed sessions wrote, in a shape
/// this build doesn't read, if so: its clones in the tickets (`sandbox_clone`), a list of closed
/// ones (`clones_left`), or a project's setting as it saved it (`sandbox`, where this build's is
/// `sandboxed`). This build would drop them, losing track of the clones or starting a sandboxed
/// project's sessions unsandboxed. Both readers of the state go by it: `read_json` and the git
/// guard's (`clone::read_listed`).
pub fn old_sandbox_state(text: &[u8]) -> Option<String> {
    let marks: DevMarks = serde_json::from_slice(text).ok()?;
    let old = marks.clones_left.is_some()
        || marks.tickets.iter().any(|t| t.sandbox_clone.is_some())
        || marks.projects.iter().any(|p| p.sandbox.is_some());
    old.then(|| {
        "it holds sandboxed sessions as an earlier development build saved them; close those \
         tickets and turn the setting off with that build first"
            .to_string()
    })
}

/// Reads a saved file, or the default when there is none yet. Any other failure is an error and
/// the file is left as it is: the first save would replace whatever couldn't be read, which may
/// be every project and account, or state a newer taskman wrote. A file of a newer format than
/// `T::FORMAT`, or one `T::refused`, is refused before anything else in it is read.
pub fn read_json<T: Stored>(path: &Path) -> Result<T, String> {
    let left = "It was left as it is. If a newer taskman wrote it, run that one (taskman update installs the latest)";
    let aside = "otherwise fix the file, or move it aside to start without it.";
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        // Not text at all, which no taskman writes: as broken as invalid JSON.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Err(format!(
                "couldn't read {}: it isn't UTF-8 text\n{left}; {aside}",
                tilde(path)
            ));
        }
        Err(e) => return Err(format!("couldn't read {}: {e}", tilde(path))),
    };
    let format = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("format")?.as_u64());
    if let Some(n) = format
        && n > T::FORMAT
    {
        return Err(format!(
            "couldn't read {}: it's in format {n}, and this taskman reads format {} and \
             older\n{left}.",
            tilde(path),
            T::FORMAT
        ));
    }
    if let Some(why) = T::refused(&text) {
        return Err(format!("couldn't read {}: {why}", tilde(path)));
    }
    serde_json::from_str(&text)
        .map_err(|e| format!("couldn't read {}: {e}\n{left}; {aside}", tilde(path)))
}

/// Held while the TUI runs, so a second one on the same state folder is refused: each rewrites
/// tickets.json from memory, so the last to save would undo the other's changes. An advisory
/// lock rather than a pid file: the system drops it when the process ends, however it ends.
pub struct Lock {
    _file: std::fs::File,
}

pub fn lock() -> Result<Lock, String> {
    lock_in(&state_dir())
}

fn lock_in(dir: &Path) -> Result<Lock, String> {
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsRawFd;
    let path = dir.join("lock");
    let open = || {
        private_dir(dir)?;
        std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)
    };
    let mut file = open().map_err(|e| format!("couldn't open {}: {e}", tilde(&path)))?;
    // A command asking whether taskman runs (`locked`) holds the lock for a moment, so it's tried
    // a few times before another taskman counts as running.
    let mut tries = 0;
    // SAFETY: flock on a descriptor this function owns; it reads or writes no memory.
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        tries += 1;
        if tries < LOCK_TRIES {
            std::thread::sleep(LOCK_RETRY);
            continue;
        }
        let mut pid = String::new();
        let _ = file.read_to_string(&mut pid);
        let pid = pid.trim();
        let pid = if pid.is_empty() { String::new() } else { format!(" (pid {pid})") };
        return Err(already_running(dir, &pid));
    }
    // The pid names the other taskman in that message, and tells the service's supervisor its own
    // taskman's lock from another's (`service::supervise`); the lock is what counts.
    let _ = file
        .set_len(0)
        .and_then(|()| file.rewind())
        .and_then(|()| write!(file, "{}", std::process::id()));
    Ok(Lock { _file: file })
}

/// How many times, and how often, `lock` tries a lock that's held before giving up on it.
const LOCK_TRIES: u32 = 10;
const LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(20);

/// Whether a taskman holds the state folder's lock (`lock`): whether one is running on it. The
/// lock is the TUI's for as long as its process lives, however busy its loop is, unlike the
/// inbox's heartbeat. Tested by taking it shared, and so only for a moment, which `lock` waits
/// out; never created here.
pub fn locked() -> bool {
    locked_in(&state_dir())
}

fn locked_in(dir: &Path) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(file) = std::fs::File::open(dir.join("lock")) else { return false };
    // SAFETY: flock on a descriptor this function owns; it reads or writes no memory.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        // Closing the file lets it go too; this is sooner.
        // SAFETY: as above.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        return false;
    }
    std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
}

/// Why a second taskman won't start on the state folder `dir`; `pid` is ` (pid N)` when known.
pub fn already_running(dir: &Path, who: &str) -> String {
    format!(
        "another taskman is already running{who} with {}. Two would overwrite each other's saves: use that one, or quit it ({} q) and start again.",
        tilde(dir),
        crate::keys::prefix()
    )
}

/// Creates folder `dir` if need be and makes it the user's alone (0700). The state folder holds
/// the inbox, which adds tickets and agents, and the sessions' status files; the config folder
/// names accounts and token commands.
pub fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

pub fn save(saved: &Saved) -> anyhow::Result<()> {
    write_atomic(&state_dir().join("tickets.json"), &serde_json::to_vec_pretty(saved)?)
}

/// Writes `bytes` to `path` whole or not at all: to a file beside it, synced to disk, then renamed
/// over it; a crash leaves the old file or the new one, never an empty or a half-written one. The
/// folder is synced after, where the system lets it be, so the rename itself lasts too.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    Ok(write_renamed(path, bytes, Sync::Lenient)?)
}

/// Reads a file others may have put there, which must be a regular one of `most` bytes at most.
/// It's opened without following a link or waiting on a pipe, then checked, so nothing put in its
/// folder meanwhile can hold up the thread reading it.
pub fn read_regular(path: &Path, most: u64) -> Result<String, String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("it isn't a regular file".into());
    }
    let mut text = String::new();
    // Read no further than that, whatever it has grown to since.
    f.take(most + 1).read_to_string(&mut text).map_err(|e| e.to_string())?;
    if meta.len() > most || text.len() as u64 > most {
        return Err(format!("it's over {most} bytes, far more than it should hold"));
    }
    Ok(text)
}

/// `write_unsynced` over the name `path` itself: a link there is replaced, and what it leads to
/// left alone.
pub fn write_over(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    Ok(write_beside(path, bytes, Sync::None)?)
}

/// `write_atomic` without the syncs, for a file rewritten all the time whose loss costs nothing:
/// the inbox heartbeat, of which only the time is read. Syncing it would commit the disk's
/// journal every second for as long as taskman runs.
pub fn write_unsynced(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    Ok(write_renamed(path, bytes, Sync::None)?)
}

/// `write_atomic` for a record whose loss would be taken for something it isn't (a sandboxed
/// clone's byte reservation and counter, its imports' generations): every sync must succeed, the
/// file's and then its folder's, or it's an error, never success. Elsewhere a system that can't
/// sync keeps working; these records are new, so no setup that works today is refused.
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(dead_code, reason = "only sandboxed sessions' clones use it, on Linux")
)]
pub fn write_durable(path: &Path, bytes: &[u8]) -> Result<(), Unlasting> {
    write_renamed(path, bytes, Sync::Strict)
}

/// Makes a file a strict write left in place but `Unsure` last, or one already lasting stay so:
/// its folder synced, any failure an error.
#[cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, reason = "only sandboxed sessions' clones use it, on Linux")
)]
pub fn make_last(path: &Path) -> std::io::Result<()> {
    let path = &link_target(path);
    match path.parent() {
        Some(dir) => sync_folder(path, dir),
        None => Ok(()),
    }
}

/// Syncs folder `dir`, where `path` was just renamed in.
fn sync_folder(path: &Path, dir: &Path) -> std::io::Result<()> {
    let synced = std::fs::File::open(dir).and_then(|d| d.sync_all());
    // In place of the real sync's answer, so a caller that drops it fails the test.
    #[cfg(test)]
    let synced = {
        let ending = FAIL_DIR_SYNC
            .with_borrow_mut(|f| f.take_if(|end| path.to_string_lossy().ends_with(*end)).is_some());
        let mut at = FAIL_DIR_SYNC_AT.lock().unwrap();
        let exact = at.iter().position(|p| p == path).map(|k| at.remove(k)).is_some();
        match ending || exact {
            true => Err(std::io::Error::other("injected")),
            false => synced,
        }
    };
    #[cfg(not(test))]
    let _ = path;
    synced
}

/// A write that may not last, and whether the file was replaced.
#[derive(Debug)]
pub enum Unlasting {
    /// The file is as it was.
    NotWritten(std::io::Error),
    /// The new file is in place, but a crash could still take it back: the caller can't count
    /// on it, nor on its being gone.
    Unsure(std::io::Error),
}

impl std::fmt::Display for Unlasting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unlasting::NotWritten(e) => write!(f, "{e}"),
            Unlasting::Unsure(e) => write!(f, "written, but its folder couldn't be synced: {e}"),
        }
    }
}

impl std::error::Error for Unlasting {}

#[derive(Clone, Copy, PartialEq)]
enum Sync {
    None,
    /// What the system can't sync is kept unsynced.
    Lenient,
    Strict,
}

#[cfg(test)]
thread_local! {
    /// Has this thread's next strict write to a file whose name ends so fail its folder's sync,
    /// once, after the rename.
    pub(crate) static FAIL_DIR_SYNC: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

/// Files whose next strict write, on any thread (a worker's), fails its folder's sync once, by
/// their whole path: a test's own state folder, so no other test's.
#[cfg(test)]
pub(crate) static FAIL_DIR_SYNC_AT: std::sync::Mutex<Vec<PathBuf>> =
    std::sync::Mutex::new(Vec::new());

fn write_renamed(path: &Path, bytes: &[u8], sync: Sync) -> Result<(), Unlasting> {
    // A link (stow, home-manager) stays one: the file it leads to is what's written.
    write_beside(&link_target(path), bytes, sync)
}

/// `write_renamed` with no link followed: to a file beside `path`, renamed over it.
fn write_beside(path: &Path, bytes: &[u8], sync: Sync) -> Result<(), Unlasting> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(Unlasting::NotWritten)?;
    }
    // This process's and this write's own, so two taskmans or two threads saving the same file
    // never rename each other's half-written one.
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{n}.tmp", std::process::id()));
    // The file's own mode carries over: a config.json kept at 0600 outside taskman's folder stays
    // so. A new file is the user's alone, whatever the umask.
    let mode = match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => m.permissions().mode() & 0o777,
        _ => 0o600,
    };
    let write = || -> std::io::Result<()> {
        let mut f =
            std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        // `mode` above is masked by the umask; this isn't.
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.write_all(bytes)?;
        // A system that can't sync a file (some network and virtual filesystems) still keeps it,
        // but for a strict write.
        if sync != Sync::None
            && let Err(e) = f.sync_all()
            && (sync == Sync::Strict
                || e.kind() != std::io::ErrorKind::Unsupported
                    && e.raw_os_error() != Some(libc::EINVAL))
        {
            return Err(e);
        }
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(Unlasting::NotWritten(e));
    }
    let Some(dir) = path.parent() else { return Ok(()) };
    match sync {
        Sync::None => {}
        Sync::Lenient => {
            if let Ok(d) = std::fs::File::open(dir) {
                let _ = d.sync_all();
            }
        }
        Sync::Strict => sync_folder(path, dir).map_err(Unlasting::Unsure)?,
    }
    Ok(())
}

/// The file `path` leads to through links, one at a time, so a link to a file not there yet
/// leads to where it would be; `path` itself when it isn't a link. Gives up on a loop.
fn link_target(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        let Ok(to) = std::fs::read_link(&p) else { return p };
        p = match p.parent() {
            Some(dir) => dir.join(to),
            None => to,
        };
    }
    path.to_path_buf()
}

/// Shortens a path under $HOME to `~/...` for display.
pub fn tilde(p: &Path) -> String {
    match p.strip_prefix(home()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

// ---- accounts ----------------------------------------------------------------------------

/// How long a `cmd:` token command may take: long enough to unlock a password manager in its own
/// window. taskman reads tokens in the background, so a slow one only delays its tracker panels.
const TOKEN_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Credentials a project uses for its tracker. Holds where the token comes from, never the
/// token itself. A Jira token belongs to a person and works on every site they can reach, so one
/// Jira account can serve many projects; a Linear key belongs to one workspace.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Account {
    /// Stable id that projects refer to, like `jira-1`.
    #[serde(default)]
    pub id: String,
    pub provider: Provider,
    /// Linear: the workspace. Jira: a site to test the connection against (any works).
    #[serde(default)]
    pub site: String,
    /// Jira only: the Atlassian account email.
    #[serde(default)]
    pub email: String,
    /// `env:NAME` reads an environment variable; `cmd:COMMAND` runs a command (a password
    /// manager, say) and uses its output; `keychain:NAME` reads taskman's item in the OS keychain.
    pub token: String,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Account {
    pub fn matches(&self, t: &Tracker) -> bool {
        self.provider == t.provider && same_site(&self.site, &t.site)
    }

    /// Who the account is: the email it signs in with, or else the one site its key belongs to
    /// (Jira's email, Linear's workspace).
    pub fn who(&self) -> String {
        let p = self.provider;
        if p.signs_in_with_email() && !self.email.is_empty() {
            self.email.clone()
        } else if !p.account_spans_sites() && !self.site.is_empty() {
            self.site.clone()
        } else {
            p.label().to_string()
        }
    }

    /// How the account appears in pickers: who it is and a short source. The full source is on
    /// the account's own Settings page; `account_labels` tells apart accounts this would merge.
    pub fn label(&self) -> String {
        format!("{} · {}", self.who(), short_source(&self.token))
    }

    pub fn resolve_token(&self) -> Result<String, String> {
        resolve_token(&self.token, TOKEN_LIMIT)
    }
}

/// Whether an account's `token` says where to read the token from, as it must, rather than being
/// the token. The account form refuses anything else, but an older version saved it as typed.
pub fn is_token_source(token: &str) -> bool {
    token.starts_with("env:")
        || token.starts_with("cmd:")
        || crate::keychain::name_of(token).is_some()
}

/// `$NAME` or `${NAME}`, as people used to the shell type it, as `env:NAME`; anything else as it
/// is. Only a plain variable name converts: `$(cmd)` or `$FOO bar` stays as typed, to be refused.
pub fn env_source_from_shell(token: &str) -> String {
    let name = token
        .strip_prefix('$')
        .map(|n| n.strip_prefix('{').map_or(Some(n), |b| b.strip_suffix('}')));
    match name {
        Some(Some(name)) if is_env_name(name) => format!("env:{name}"),
        _ => token.to_string(),
    }
}

pub(crate) fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The token `source` (`env:NAME`, `cmd:COMMAND` or `keychain:NAME`) gives, or why it gives none.
fn resolve_token(source: &str, limit: std::time::Duration) -> Result<String, String> {
    if let Some(var) = source.strip_prefix("env:") {
        let var = var.trim();
        return std::env::var(var).ok().filter(|v| !v.trim().is_empty()).ok_or_else(|| {
            let service = runs_in_the_service().then(crate::service::service_shell);
            let shell = std::env::var("SHELL").unwrap_or_default();
            let zdotdir = std::env::var_os("ZDOTDIR").map(PathBuf::from);
            unset_error(var, service.as_deref(), &shell, &home(), zdotdir.as_deref())
        });
    }
    if let Some(name) = crate::keychain::name_of(source) {
        return crate::keychain::Keychain::os().read(name);
    }
    if let Some(cmd) = source.strip_prefix("cmd:") {
        let out = crate::proc::run(std::process::Command::new("sh").args(["-c", cmd]), limit).map_err(|e| {
            match e.kind() {
                std::io::ErrorKind::TimedOut => format!(
                    "the token command didn't finish within {}s; it runs without a terminal, so it can't ask for a password there",
                    limit.as_secs()
                ),
                _ => format!("could not run the token command: {e}"),
            }
        })?;
        let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return match (out.status.success() && !token.is_empty(), why.is_empty()) {
            (true, _) => Ok(token),
            (false, true) => Err(format!("the token command printed no token; {SEE_GUIDE}")),
            (false, false) => Err(format!("the token command failed: {why}; {SEE_GUIDE}")),
        };
    }
    // Saved by an older version, whose account form took the token itself. Never repeat it.
    Err(format!(
        "the token field holds the token itself; change it to env:VAR or cmd:COMMAND in taskman's Settings ({} ,) to keep the token out of config.json",
        crate::keys::prefix()
    ))
}

/// Where a failed token source sends the user.
const SEE_GUIDE: &str = "see Storing a token in taskman's guide";

/// Where a variable a token needs wasn't set, in that error; the title form stops there.
pub(crate) const NOT_IN_THE_SHELL: &str = " in the shell taskman started from";

/// The same, in the background service's taskman.
pub(crate) const NOT_IN_THE_SERVICE: &str = " in taskman's background service";

/// The startup file bash reads in a new terminal. On macOS (`mac`) Terminal starts bash as a login
/// shell, as the background service does everywhere (`login_file`); a login bash reads, as bash's
/// manual puts it, the first of ~/.bash_profile, ~/.bash_login and ~/.profile in `home` that
/// exists and is readable, and not ~/.bashrc: adding to a ~/.bash_profile that isn't there would
/// make it, and bash would stop reading an existing ~/.profile.
fn bash_file(mac: bool, home: &Path) -> &'static str {
    if !mac {
        return "~/.bashrc";
    }
    let readable = |f: &&str| {
        let path = home.join(f);
        path.is_file() && std::fs::File::open(&path).is_ok()
    };
    let read = [".bash_profile", ".bash_login", ".profile"].into_iter().find(readable);
    match read {
        Some(".bash_login") => "~/.bash_login",
        Some(".profile") => "~/.profile",
        _ => "~/.bash_profile",
    }
}

/// Why the variable `var` gave no token, and what to do: set it where `shell` reads it at start
/// (`bash`, `bash_file`'s, for bash), then start taskman from a new terminal, which has it.
fn unset(var: &str, shell: &str, bash: &str) -> String {
    let file = match shell.rsplit('/').next() {
        Some("zsh") => "~/.zshrc".to_string(),
        Some("bash") => bash.to_string(),
        _ => format!("your shell's startup file (~/.zshrc for zsh, {bash} for bash)"),
    };
    format!(
        "{var} isn't set{NOT_IN_THE_SHELL}: add export {var}=… to {file}, then open a new terminal and start taskman there"
    )
}

/// Whether this runs in the background service: its taskman, or a command a session in it runs.
/// There, variables come from the service's login shell. Never in unit tests, which may themselves
/// run in a session of a service.
fn runs_in_the_service() -> bool {
    !cfg!(test) && (crate::is_service_pane() || crate::service::inside_the_service())
}

/// Why the variable `var` gave no token, and what to do. `service`: the shell the background
/// service starts through (`service::service_shell`), when this runs in it; else `shell`, the
/// user's, as taskman started from a terminal. `zdotdir`: zsh's `ZDOTDIR`, if set.
fn unset_error(
    var: &str,
    service: Option<&str>,
    shell: &str,
    home: &Path,
    zdotdir: Option<&Path>,
) -> String {
    match service {
        Some(service) => unset_in_service(var, service, &login_file(service, home, zdotdir)),
        None => unset(var, shell, bash_file(cfg!(target_os = "macos"), home)),
    }
}

/// The file in `home` that `shell`, the background service's (`service::service_shell`), reads
/// at start: the service starts taskman through it as a login shell, which reads neither ~/.bashrc
/// nor ~/.zshrc. `zdotdir`: zsh's `ZDOTDIR`, where it reads its files instead, when it's set (in
/// ~/.zshenv, say, which every zsh reads, the service's too).
pub fn login_file(shell: &str, home: &Path, zdotdir: Option<&Path>) -> String {
    match shell.rsplit('/').next() {
        Some("zsh") => match zdotdir.filter(|d| d.is_absolute()) {
            Some(dir) => tilde(&dir.join(".zprofile")),
            None => "~/.zprofile".into(),
        },
        Some("bash") => bash_file(true, home).into(),
        // `yash -l`, not in POSIX mode (it would be as sh), reads ~/.yash_profile.
        Some("yash") => "~/.yash_profile".into(),
        // sh, dash, ksh and the rest, and /bin/sh, which the service runs for other shells.
        _ => "~/.profile".into(),
    }
}

/// Why the variable `var` gave the background service no token: it's set where the service's
/// `shell` doesn't look, or not at all. `file` is the one it reads (`login_file`). The shell is
/// named, as for fish, csh or nushell the service starts through /bin/sh rather than the user's.
fn unset_in_service(var: &str, shell: &str, file: &str) -> String {
    let name = shell.rsplit('/').next().unwrap_or(shell);
    format!(
        "{var} isn't set{NOT_IN_THE_SERVICE}: add export {var}=… to {file}, which the service \
         reads as it starts through {name}, then quit taskman ({} q) and run taskman attach",
        crate::keys::prefix()
    )
}

/// What pickers show for a token saved as typed by an older version: never the token.
const RAW_TOKEN: &str = "token saved in config (fix in Settings)";

/// A token source short enough for a picker: `env:NAME` whole, `cmd:` and the command's first
/// word (its file name, when that's a path), `keychain` for the keychain.
pub fn short_source(token: &str) -> String {
    let token = token.trim();
    if !is_token_source(token) {
        return RAW_TOKEN.into();
    }
    if crate::keychain::name_of(token).is_some() {
        return "keychain".into();
    }
    let Some(cmd) = token.strip_prefix("cmd:") else { return token.to_string() };
    let first = cmd.split_whitespace().next().unwrap_or_default();
    format!("cmd:{}", first.rsplit('/').find(|s| !s.is_empty()).unwrap_or(first))
}

/// The whole source, for pickers where the short one wouldn't tell accounts apart.
fn full_source(token: &str) -> String {
    let token = token.trim();
    if is_token_source(token) { token.to_string() } else { RAW_TOKEN.into() }
}

/// Picker labels for `accounts`, one each and all different. Where short labels would be the
/// same, those accounts show their full source, which the form cuts in the middle to fit (commands
/// usually differ at their ends); identical sources add the id.
pub fn account_labels(accounts: &[&Account]) -> Vec<String> {
    let same = |a: &Account, f: fn(&Account) -> String| {
        accounts.iter().filter(|b| f(b) == f(a)).count() > 1
    };
    let full = |a: &Account| format!("{} · {}", a.who(), full_source(&a.token));
    accounts
        .iter()
        .map(|a| match () {
            _ if !same(a, Account::label) => a.label(),
            _ if !same(a, full) => full(a),
            _ => format!("{} ({})", full(a), a.id),
        })
        .collect()
}

/// The `layout` setting: the sidebar beside the session, or tiles that zoom from every project
/// to one project's cards to one session (`app::tiles`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Layout {
    #[default]
    Sidebar,
    Tiles,
}

impl Layout {
    pub const ALL: [Layout; 2] = [Layout::Sidebar, Layout::Tiles];

    /// As config.json spells it.
    pub fn name(self) -> &'static str {
        match self {
            Layout::Sidebar => "sidebar",
            Layout::Tiles => "tiles",
        }
    }

    /// As Settings shows it.
    pub fn label(self) -> &'static str {
        match self {
            Layout::Sidebar => "Sidebar",
            Layout::Tiles => "Tiles",
        }
    }

    pub fn parse(s: &str) -> Option<Layout> {
        Layout::ALL.into_iter().find(|l| l.name().eq_ignore_ascii_case(s.trim()))
    }
}

impl Serialize for Layout {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.name())
    }
}

/// A value this build doesn't know, from a newer taskman or a hand edit, opens the sidebar rather
/// than failing the whole config, which would stop taskman starting.
impl<'de> Deserialize<'de> for Layout {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(v.as_str().and_then(Layout::parse).unwrap_or_default())
    }
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Config {
    #[serde(default)]
    pub format: ConfigFormat,
    #[serde(default)]
    pub accounts: Vec<Account>,
    /// Install new releases in the background; off only says one is out.
    #[serde(default = "yes")]
    pub auto_update: bool,
    /// The key before every taskman command.
    #[serde(default)]
    pub prefix: crate::keys::Prefix,
    /// Seconds a session goes unselected before it's put to sleep (stopped, to free its memory);
    /// None never. Missing means `SLEEP_AFTER`.
    #[serde(default = "sleep_after")]
    pub sleep_after: Option<u64>,
    /// The most sessions to keep awake: past it, the least recently selected idle ones sleep
    /// whatever the time. None for no limit.
    #[serde(default)]
    pub max_awake: Option<usize>,
    /// The rows of history each session keeps, read when it starts. Missing means `SCROLLBACK`.
    #[serde(default = "scrollback")]
    pub scrollback: usize,
    /// Light or dark, or `auto` to ask the terminal.
    #[serde(default)]
    pub theme: crate::theme::Setting,
    /// What taskman opens with: the sidebar beside the session, or tiles to zoom through.
    #[serde(default)]
    pub layout: Layout,
    /// How to notify a session waiting on you while you're away from taskman (`notify`).
    #[serde(default)]
    pub notify: crate::notify::Setting,
    /// The limit the user sets on each CLI's usage, as a percent of the week's limit its login
    /// reports: a whole number from 1 to 100, read through `Cli::limit`. None is no limit. This
    /// and the cap's two below are held as the file has them rather than as numbers: a value
    /// that isn't one is then read as not set and said at start (`Config::odd_limits`), where a
    /// typed field would make the whole file one taskman can't read, and taskman wouldn't
    /// start. Such a value stays in the file until General is next saved, which writes what
    /// the form shows (`App::submit_general`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_limit_percent: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_limit_percent: Option<serde_json::Value>,
    /// The limit for a Claude login that reports no usage limits: a monthly spending cap, in
    /// dollars, read through `claude_cap`. The footer shows an estimate of the month's spend as
    /// a share of it (`spend`). None is no limit, and shows nothing. Which of this and the
    /// percent is in use goes by what the login reports (`App::limit_unit`); the other is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_cap_usd: Option<serde_json::Value>,
    /// The day of the month that cap resets on, at local midnight, read through `cap_day`: 1 to
    /// 31, a shorter month's last day. None is the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_cap_day: Option<serde_json::Value>,
    /// The address of the hosting service `taskman remote` drives: saved by `taskman remote login`,
    /// which asks for it, or by hand. The TUI only keeps the file's (`App::save_config`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    /// `taskman voice` may be used: on a Mac only so far, and off unless turned on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub voice: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

/// The day of the month a cap resets on unless the config says otherwise.
const FIRST_DAY: u8 = 1;

/// How long a session goes unselected before it sleeps, unless the config says otherwise: long
/// enough that a ticket put down for a meeting or a review is still running when you're back,
/// short enough that an afternoon's tickets don't all stay in memory the next day.
pub const SLEEP_AFTER: u64 = 3600;

fn sleep_after() -> Option<u64> {
    Some(SLEEP_AFTER)
}

/// The rows of history a session keeps, unless the config says otherwise: what Alacritty and
/// zellij keep. A row takes 32 bytes for each column up to its last character (vt100's cells).
pub const SCROLLBACK: usize = 10_000;

fn scrollback() -> usize {
    SCROLLBACK
}

impl Default for Config {
    fn default() -> Self {
        Self {
            format: ConfigFormat,
            accounts: Vec::new(),
            auto_update: true,
            prefix: crate::keys::Prefix::default(),
            sleep_after: sleep_after(),
            max_awake: None,
            scrollback: SCROLLBACK,
            theme: crate::theme::Setting::Auto,
            layout: Layout::Sidebar,
            notify: crate::notify::Setting::Auto,
            claude_limit_percent: None,
            codex_limit_percent: None,
            claude_cap_usd: None,
            claude_cap_day: None,
            remote_url: None,
            voice: false,
            extra: Extra::new(),
        }
    }
}

fn yes() -> bool {
    true
}

impl Config {
    /// The monthly spending cap for Claude in millionths of a dollar, when one is set: a number
    /// of dollars above zero. Anything else set by hand is no cap (`odd_limits`).
    pub fn claude_cap(&self) -> Option<u64> {
        let dollars = self.claude_cap_usd.as_ref()?.as_f64()?;
        crate::spend::micros(dollars).filter(|cap| *cap > 0)
    }

    /// Sets that cap, in millionths of a dollar; None for no cap.
    pub fn set_claude_cap(&mut self, cap: Option<u64>) {
        self.claude_cap_usd = cap.map(|cap| crate::spend::usd(cap).into());
    }

    /// The day of the month the cap resets on, when the file names one: a whole number from 1
    /// to 31.
    fn cap_day_set(&self) -> Option<u8> {
        let day = self.claude_cap_day.as_ref()?.as_u64()?;
        u8::try_from(day).ok().filter(|day| (1..=31).contains(day))
    }

    /// The day of the month the cap resets on: the first unless the file names another.
    /// Anything else set by hand is the first too (`odd_limits`).
    pub fn cap_day(&self) -> u8 {
        self.cap_day_set().unwrap_or(FIRST_DAY)
    }

    /// Sets that day, 1 to 31. The first isn't written, being what's assumed.
    pub fn set_cap_day(&mut self, day: u8) {
        self.claude_cap_day = (day != FIRST_DAY).then(|| day.into());
    }

    /// The keys of the limits this file sets to something that isn't a value for them: read as
    /// not set, which taskman says at start (`App::say_odd_limits`) rather than refuse the file,
    /// and gone from it once General is saved (`drop_odd_limits`).
    pub fn odd_limits(&self) -> Vec<&'static str> {
        let mut odd: Vec<&'static str> =
            Cli::ALL.into_iter().filter(|cli| cli.limit_odd(self)).map(Cli::limit_key).collect();
        if self.claude_cap_usd.is_some() && self.claude_cap().is_none() {
            odd.push("claude_cap_usd");
        }
        if self.claude_cap_day.is_some() && self.cap_day_set().is_none() {
            odd.push("claude_cap_day");
        }
        odd
    }

    /// Takes out each limit that isn't a value for its key (`odd_limits`), so the file says
    /// what taskman goes by.
    pub fn drop_odd_limits(&mut self) {
        for cli in Cli::ALL {
            if cli.limit_odd(self) {
                cli.set_limit(self, None);
            }
        }
        if self.claude_cap().is_none() {
            self.claude_cap_usd = None;
        }
        if self.cap_day_set().is_none() {
            self.claude_cap_day = None;
        }
    }

    /// The account a project's tracker uses: the one it names, else one on the same site, else
    /// (Jira only, whose tokens work on every site) the only Jira account.
    pub fn account_for(&self, t: &Tracker) -> Option<usize> {
        if !t.provider.needs_account() {
            return None;
        }
        if let Some(id) = &t.account {
            return self.accounts.iter().position(|a| &a.id == id);
        }
        if let Some(i) = self.accounts.iter().position(|a| a.matches(t)) {
            return Some(i);
        }
        if !t.provider.account_spans_sites() {
            return None; // a Linear key belongs to one workspace
        }
        let any: Vec<usize> =
            (0..self.accounts.len()).filter(|&i| self.accounts[i].provider == t.provider).collect();
        (any.len() == 1).then(|| any[0])
    }

    pub fn next_id(&self, provider: Provider) -> String {
        let prefix = provider.label().to_lowercase();
        let n = (1..)
            .find(|n| !self.accounts.iter().any(|a| a.id == format!("{prefix}-{n}")))
            .unwrap_or(1);
        format!("{prefix}-{n}")
    }
}

pub fn config_path() -> PathBuf {
    if cfg!(test) {
        return state_dir().join("config.json");
    }
    if let Some(p) = taskman_config() {
        return p;
    }
    let base = xdg("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"));
    base.join("taskman").join("config.json")
}

/// The file `TASKMAN_CONFIG` names; empty is unset. A relative path is kept, as the user's own
/// choice, but `taskman uninstall` refuses it. The TUI and `taskman resume` make it full before
/// they start any session (`main::inherit_full_paths`), so a session in a worktree reads the same
/// file.
fn taskman_config() -> Option<PathBuf> {
    std::env::var_os("TASKMAN_CONFIG").filter(|p| !p.is_empty()).map(PathBuf::from)
}

pub fn load_config() -> Result<Config, String> {
    read_json(&config_path())
}

pub fn save_config(c: &Config) -> anyhow::Result<()> {
    if let Some(dir) = own_config_dir() {
        private_dir(&dir)?;
    }
    write_atomic(&config_path(), &serde_json::to_vec_pretty(c)?)
}

/// taskman's own config folder; None when `TASKMAN_CONFIG` puts the file in a folder that may hold
/// other things, whose permissions are the user's business.
pub fn own_config_dir() -> Option<PathBuf> {
    taskman_config().is_none().then(|| config_path().parent().map(Path::to_path_buf)).flatten()
}

/// Compares Jira sites by host, so `https://example.atlassian.net/` and
/// `example.atlassian.net` agree.
pub fn same_site(a: &str, b: &str) -> bool {
    site_host(a).eq_ignore_ascii_case(&site_host(b))
}

pub fn site_host(s: &str) -> String {
    let s = s.trim();
    let s = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    s.split('/').next().unwrap_or("").to_string()
}

/// Normalises a Jira site to `https://host`.
pub fn jira_base(site: &str) -> String {
    format!("https://{}", site_host(site))
}

pub fn project_name(repo: &Path) -> String {
    repo.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| repo.display().to_string())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_folder_is_taken_by_the_other_tickets_only() {
        let ticket = |key: &str, cwd: &str, making: Option<&str>| -> Ticket {
            serde_json::from_value(serde_json::json!({
                "key": key, "repo": "/src/acme", "cwd": cwd,
                "pending_worktree": making.map(|m| serde_json::json!({ "making": m })),
            }))
            .unwrap()
        };
        let tickets = [
            ticket("ENG-1", "/src/acme-ENG-1", None),
            ticket("ENG-2", "/src/acme", Some("/src/acme-ENG-2")),
            ticket("ENG-3", "/src/acme", None),
            // Two in one folder, from before a worktree was one ticket's.
            ticket("ENG-4", "/src/shared", None),
            ticket("ENG-5", "/src/shared", None),
        ];
        let taken = |key| taken(tickets.iter(), Path::new("/src/acme"), key);
        let paths = |p: &[&str]| p.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(taken("ENG-1"), paths(&["/src/acme-ENG-2", "/src/shared", "/src/shared"]));
        assert_eq!(taken("ENG-4"), paths(&["/src/acme-ENG-1", "/src/acme-ENG-2"]));
    }

    /// A strict write whose folder can't be synced says so: the file is replaced, but it's no
    /// success. One that can't be made at all leaves the file as it was.
    #[test]
    fn a_durable_write_says_when_it_may_not_last() {
        let dir = scratch::dir();
        let file = dir.join("a.reserved");
        write_durable(&file, b"one").unwrap();
        FAIL_DIR_SYNC.set(Some(".reserved"));
        let Err(Unlasting::Unsure(_)) = write_durable(&file, b"two") else { panic!("lasting") };
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        write_durable(&file, b"three").unwrap();
        let blocked = dir.join("in-the-way");
        std::fs::create_dir_all(blocked.join("x")).unwrap();
        let Err(Unlasting::NotWritten(_)) = write_durable(&blocked, b"four") else {
            panic!("written")
        };
        assert!(blocked.join("x").is_dir());
        assert!(
            std::fs::read_dir(&dir).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp"))
        );
    }
    use serde_json::Value;

    fn scratch(name: &str) -> PathBuf {
        let dir = crate::store::scratch::dir().join("store").join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Reads `json` as a saved file; returns the result and whether the file is still as written.
    fn read<T: Stored>(name: &str, json: &str) -> (Result<T, String>, bool) {
        let path = scratch(name).join("tickets.json");
        std::fs::write(&path, json).unwrap();
        let res = read_json(&path);
        (res, std::fs::read_to_string(&path).is_ok_and(|s| s == json))
    }

    #[test]
    fn a_missing_file_is_empty_state() {
        let saved: Saved = read_json(&scratch("missing").join("tickets.json")).unwrap();
        assert!(saved.projects.is_empty() && saved.tickets.is_empty());
        let config: Config = read_json(&scratch("missing-config").join("config.json")).unwrap();
        assert!(config.auto_update);
    }

    #[test]
    fn keeps_state_written_by_a_newer_taskman() {
        // A provider this build doesn't know, as `local` was to builds before it.
        let newer = r#"{"projects":[{"name":"acme","repo":"/src/acme","tracker":{"provider":"youtrack","site":"acme"}}]}"#;
        let (res, kept) = read::<Saved>("newer", newer);
        let e = res.unwrap_err();
        assert!(e.contains("unknown variant `youtrack`") && e.contains("newer taskman"), "{e}");
        assert!(kept);
        let config = r#"{"accounts":[{"id":"x-1","provider":"youtrack","token":"env:X"}]}"#;
        let (res, kept) = read::<Config>("newer-config", config);
        assert!(res.is_err() && kept);
    }

    #[test]
    fn refuses_a_newer_format_and_leaves_the_file() {
        // Read first, whatever else in the file this build can't read either.
        let newer = r#"{"format": 4, "projects": [{"name": "acme", "repo": "/src/acme", "tracker": {"provider": "youtrack", "site": "acme"}}]}"#;
        let (res, kept) = read::<Saved>("format", newer);
        let e = res.unwrap_err();
        assert!(
            e.contains("format 4") && e.contains("newer taskman wrote it, run that one"),
            "{e}"
        );
        assert!(kept);
        let (res, kept) = read::<Config>("format-config", r#"{"accounts": [], "format": 3}"#);
        assert!(res.unwrap_err().contains("format 3") && kept);
        let (res, kept) = read::<Saved>("format-text", r#"{"format": "2"}"#);
        assert!(res.unwrap_err().contains("invalid type") && kept);
    }

    /// Whatever can't be read says what to do about it: fix the file or move it aside.
    #[test]
    fn a_broken_file_says_to_move_it_aside() {
        let dir = scratch("broken");
        let path = dir.join("tickets.json");
        for (bytes, why) in [
            (&b"{\"projects\": ["[..], "EOF while parsing"),
            (b"{\"projects\": [\xff\xfe]}", "isn't UTF-8 text"),
        ] {
            std::fs::write(&path, bytes).unwrap();
            let e = read_json::<Saved>(&path).unwrap_err();
            assert!(e.contains(why) && e.contains("left as it is"), "{e}");
            assert!(e.ends_with("or move it aside to start without it."), "{e}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }

    mod broken_files {
        use super::{Saved, read_json, scratch};
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            /// Any bytes are read or refused, never half read, and a refusal says what to do.
            #[test]
            fn any_bytes_are_read_or_refused_with_what_to_do(bytes in prop::collection::vec(any::<u8>(), 0..200)) {
                let path = scratch("any-bytes").join("tickets.json");
                std::fs::write(&path, &bytes).unwrap();
                if let Err(e) = read_json::<Saved>(&path) {
                    prop_assert!(e.contains("left as it is"), "{}", e);
                    prop_assert!(e.ends_with("to start without it.") || e.contains("in format"), "{}", e);
                }
                prop_assert_eq!(std::fs::read(&path).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn a_file_without_a_format_is_format_1() {
        for (name, json) in [("format-none", "{}"), ("format-1", r#"{"format": 1}"#)] {
            let (saved, _) = read::<Saved>(name, json);
            let saved = saved.unwrap();
            assert!(saved.extra.is_empty(), "{:?}", saved.extra);
            assert_eq!(serde_json::to_value(&saved).unwrap()["format"], 1);
            let (config, _) = read::<Config>(&format!("{name}-config"), json);
            assert_eq!(serde_json::to_value(config.unwrap()).unwrap()["format"], 1);
        }
    }

    /// A state with no clones is written as before, in format 1 with no `clones` or `clone`; one
    /// with a clone, read from format 2, in format 3, which reads back the same.
    #[test]
    fn only_a_state_with_clones_is_written_in_a_sandbox_format() {
        let plain =
            r#"{"projects":[],"tickets":[{"key":"ENG-52","repo":"/src/acme","cwd":"/src/acme"}]}"#;
        let (saved, _) = read::<Saved>("format-plain", plain);
        let mut saved = saved.unwrap();
        saved.format = Format::of(&saved);
        let text = serde_json::to_string(&saved).unwrap();
        assert!(text.starts_with(r#"{"format":1,"#), "{text}");
        assert!(!text.contains("clone"), "{text}");
        let record = r#"{"id":"0123456789abcdef","owner":{"repo":"/src/acme","key":"ENG-52"},"path":"/c/ENG-52","real":"/c/ENG-52","token":"fedcba9876543210","branch":"eng-52","default":"main","stage":"ready"}"#;
        let with = format!(
            r#"{{"format":2,"tickets":[{{"key":"ENG-52","repo":"/src/acme","cwd":"/c/ENG-52","clone":"0123456789abcdef"}}],"clones":[{record}]}}"#
        );
        let (saved, _) = read::<Saved>("format-clones", &with);
        let mut saved = saved.unwrap();
        assert_eq!(saved.clones[0].stage, crate::clone::Stage::Ready);
        assert_eq!(saved.tickets[0].clone_id.as_deref(), Some("0123456789abcdef"));
        saved.format = Format::of(&saved);
        let again = serde_json::to_value(&saved).unwrap();
        assert_eq!(again["format"], 3);
        assert_eq!(again["clones"][0], serde_json::from_str::<serde_json::Value>(record).unwrap());
    }

    /// A state an earlier development build of sandboxed sessions wrote, with its clones in the
    /// tickets, a list of closed ones and a project's setting as it saved them.
    pub(crate) const OLD_DEV_STATE: &str = r#"{"format":2,"projects":[{"name":"acme","repo":"/a","sandbox":{"on":true,"write":["~/notes"]}}],"tickets":[{"key":"ENG-52","repo":"/a","cwd":"/b","sandbox_clone":"/b"}],"clones_left":["/c"]}"#;

    /// A state an earlier development build of sandboxed sessions wrote is refused by
    /// `store::load`, not read with its clones or setting dropped, for each of its marks alone.
    #[test]
    fn refuses_an_old_development_sandbox_state() {
        let path = state_dir().join("tickets.json");
        std::fs::create_dir_all(state_dir()).unwrap();
        let mut whole: Value = serde_json::from_str(OLD_DEV_STATE).unwrap();
        std::fs::write(&path, OLD_DEV_STATE).unwrap();
        assert!(load().unwrap_err().contains("earlier development build"));
        let marks = [
            |v: &mut Value| drop(v["projects"][0].as_object_mut().unwrap().remove("sandbox")),
            |v: &mut Value| drop(v["tickets"][0].as_object_mut().unwrap().remove("sandbox_clone")),
            |v: &mut Value| drop(v.as_object_mut().unwrap().remove("clones_left")),
        ];
        for (n, mark) in marks.iter().enumerate() {
            // Only this mark left.
            let mut one = whole.clone();
            for (m, other) in marks.iter().enumerate() {
                if m != n {
                    other(&mut one);
                }
            }
            std::fs::write(&path, one.to_string()).unwrap();
            assert!(load().unwrap_err().contains("development build"), "{one}");
            mark(&mut whole);
        }
        // Without any, it's read.
        std::fs::write(&path, whole.to_string()).unwrap();
        assert!(load().is_ok(), "{whole}");
    }

    /// A record that isn't as taskman writes it is held as the state is read, the rest read as
    /// ever; one whose folder isn't a full path refuses the state.
    #[test]
    fn holds_records_it_didnt_write() {
        let path = state_dir().join("tickets.json");
        std::fs::create_dir_all(state_dir()).unwrap();
        let record = r#"{"id":"../x","owner":{"repo":"/src/acme","key":"ENG-52"},"path":"/c/ENG-52","real":"/c/ENG-52","token":"fedcba9876543210","branch":"eng-52","default":"main","stage":"ready"}"#;
        let ticket = r#"{"key":"ENG-70","repo":"/src/acme","cwd":"/src/acme"}"#;
        let state = format!(r#"{{"format":2,"tickets":[{ticket}],"clones":[{record}]}}"#);
        std::fs::write(&path, &state).unwrap();
        let saved = load().unwrap();
        assert_eq!((saved.tickets.len(), saved.clones.ok.len()), (1, 0));
        let held = &saved.clones.held[0];
        assert_eq!((held.id(), held.guard.id.as_str()), (Some("../x"), ""));
        std::fs::write(&path, state.replace(r#""path":"/c/ENG-52""#, r#""path":"c""#)).unwrap();
        assert!(load().unwrap_err().contains("isn't a full path"));
    }

    /// config.json has a ceiling of its own: a format 2 there is refused while tickets.json's
    /// is read, and config.json is written in its own format whatever the file said.
    #[test]
    fn config_and_tickets_have_ceilings_of_their_own() {
        let (config, kept) = read::<Config>("config-format", r#"{"format": 2}"#);
        assert!(config.unwrap_err().contains("format 2"));
        assert!(kept);
        let (saved, _) = read::<Saved>("tickets-format", r#"{"format": 2}"#);
        assert!(saved.is_ok());
        let (config, _) = read::<Config>("config-format-0", r#"{"format": 0}"#);
        let text = serde_json::to_string(&config.unwrap()).unwrap();
        assert!(text.starts_with(r#"{"format":1,"#), "{text}");
    }

    /// A state is written in format 3 while a clone has a record, used or held, a project is
    /// sandboxed by default, a ticket or agent is sandboxed, with no clone yet, or what a sandboxed
    /// session committed waits for the user's yes, its clone's record gone.
    #[test]
    fn a_sandbox_raises_the_format() {
        use crate::clone::Records;
        let clones = |clones| Format::of(&Saved { clones, ..Saved::default() });
        let ticket = |json: &str| {
            let t: Ticket = serde_json::from_str(json).unwrap();
            Format::of(&Saved { tickets: vec![t], ..Saved::default() })
        };
        assert_eq!(clones(Records::default()), Format(1));
        let r = crate::clone::tests::record(crate::clone::Stage::Ready);
        let mut value = serde_json::to_value(&r).unwrap();
        let worked = vec![Worked::of(&r)];
        assert_eq!(clones(Records { ok: vec![r], ..Records::default() }), Format(3));
        value["token"] = "short".into();
        let held: Records = serde_json::from_value(serde_json::json!([value])).unwrap();
        assert_eq!((held.ok.len(), clones(held)), (0, Format(3)));
        // So does a sandboxed project, with no clone yet.
        let mut project = project("acme", "/src/acme");
        let mut saved = Saved { projects: vec![project.clone()], ..Saved::default() };
        assert_eq!(Format::of(&saved), Format(1));
        project.sandboxed = true;
        saved.projects = vec![project];
        assert_eq!(Format::of(&saved), Format(3));
        // And a ticket chosen sandboxed in a project whose default isn't: format 2 would let
        // v0.1.62 make it a worktree and run it unsandboxed.
        let with = |more: &str| {
            ticket(&format!(r#"{{"key":"ENG-52","repo":"/src/acme","cwd":"/src/acme"{more}}}"#))
        };
        assert_eq!(with(""), Format(1));
        assert_eq!(with(r#","sandboxed":true"#), Format(3));
        // And one held for the user's yes, which an older build would start without it; and what
        // a later ticket would be held for.
        assert_eq!(with(r#","review":true"#), Format(3));
        assert_eq!(with(r#","pending_worktree":{"review":true}"#), Format(3));
        assert_eq!(Format::of(&Saved { worked, ..Saved::default() }), Format(3));
        const { assert!(TICKETS_FORMAT == CHOSEN_FORMAT) };
    }

    /// A state written before each session chose (format 2) gives each ticket and agent what it
    /// ran by: sandboxed with a clone or in a sandboxed project, agents included. A state of
    /// format 3 is read as it says, a missing field being normal.
    #[test]
    fn a_state_from_before_the_choice_takes_its_projects_setting() {
        let path = state_dir().join("tickets.json");
        std::fs::create_dir_all(state_dir()).unwrap();
        let record = r#"{"id":"0123456789abcdef","owner":{"repo":"/src/notes","key":"NOTE-1"},"path":"/c/NOTE-1","real":"/c/NOTE-1","token":"fedcba9876543210","branch":"note-1","default":"main","stage":"ready"}"#;
        let state = |format: u64| {
            format!(
                r#"{{"format":{format},"projects":[{{"name":"acme","repo":"/src/acme","sandboxed":true}},{{"name":"notes","repo":"/src/notes"}}],"tickets":[{{"key":"ENG-52","repo":"/src/acme","cwd":"/src/acme"}},{{"key":"acme-lead","repo":"/src/acme","cwd":"/src/acme","agent":"lead"}},{{"key":"NOTE-1","repo":"/src/notes","cwd":"/c/NOTE-1","clone":"0123456789abcdef"}},{{"key":"NOTE-2","repo":"/src/notes","cwd":"/src/notes"}}],"clones":[{record}]}}"#
            )
        };
        let chosen =
            |saved: &Saved| -> Vec<bool> { saved.tickets.iter().map(|t| t.sandboxed).collect() };
        std::fs::write(&path, state(2)).unwrap();
        assert_eq!(chosen(&load().unwrap()), [true, true, true, false]);
        std::fs::write(&path, state(3)).unwrap();
        assert_eq!(chosen(&load().unwrap()), [false, false, false, false]);
        // Written again, each says it, and reads back the same.
        std::fs::write(&path, state(2)).unwrap();
        let mut saved = load().unwrap();
        saved.format = Format::of(&saved);
        save(&saved).unwrap();
        assert_eq!(chosen(&load().unwrap()), [true, true, true, false]);
    }

    /// tickets.json and config.json with a field this build doesn't know in each struct, as a
    /// newer patch release might write them.
    const UNKNOWN_FIELDS: &str = r#"{
      "format": 1,
      "layout": {"sidebar": 30},
      "projects": [{
        "name": "acme", "repo": "/src/acme", "colour": "teal",
        "tracker": {"provider": "linear", "site": "acme", "key": "ENG", "team_id": "t-1"},
        "closed_agents": [{"name": "lead", "session_id": "sid-1", "pinned": true}],
        "worktrees": {"inside": true, "sparse": ["src"]}
      }],
      "tickets": [{
        "key": "ENG-52", "repo": "/src/acme", "cwd": "/src/acme-ENG-52", "priority": 2,
        "base": {"key": "ENG-51", "branch": "eng-51", "merged_at": null},
        "pending_worktree": {"error": "fetch failed", "attempts": 3}
      }],
      "ui": {"show_gh": false, "theme": "light"}
    }"#;
    const UNKNOWN_CONFIG: &str = r#"{
      "format": 1,
      "accounts": [{"id": "linear-1", "provider": "linear", "site": "acme", "token": "env:ACME_LINEAR_TOKEN", "scopes": ["read"]}],
      "sleep_after": null,
      "bell": "off"
    }"#;

    /// Saved only when set, so a file from before it reads and writes back the same; an older
    /// build keeps it (`extra`) rather than dropping it.
    #[test]
    fn a_tickets_label_round_trips() {
        let plain = serde_json::json!({ "key": "ENG-52", "repo": "/src/acme", "cwd": "/src/acme" });
        let t: Ticket = serde_json::from_value(plain).unwrap();
        assert_eq!(t.label, None);
        assert!(serde_json::to_value(&t).unwrap().get("label").is_none());
        let titled = Ticket { label: Some("Login".into()), ..t };
        let json = serde_json::to_value(&titled).unwrap();
        assert_eq!(json["label"], "Login");
        let back: Ticket = serde_json::from_value(json).unwrap();
        assert_eq!(back.label.as_deref(), Some("Login"));
    }

    #[test]
    fn keeps_fields_it_doesnt_know_through_a_load_and_a_save() {
        std::fs::create_dir_all(state_dir()).unwrap();
        std::fs::write(state_dir().join("tickets.json"), UNKNOWN_FIELDS).unwrap();
        std::fs::write(config_path(), UNKNOWN_CONFIG).unwrap();
        save(&load().unwrap()).unwrap();
        save_config(&load_config().unwrap()).unwrap();
        for (file, before) in [("tickets.json", UNKNOWN_FIELDS), ("config.json", UNKNOWN_CONFIG)] {
            let after = std::fs::read_to_string(state_dir().join(file)).unwrap();
            let after: Value = serde_json::from_str(&after).unwrap();
            assert_kept(&serde_json::from_str(before).unwrap(), &after, file);
        }
        // Still read for what they are: the ones this build knows aren't taken as unknown.
        let saved = load().unwrap();
        assert_eq!(saved.projects[0].tracker.as_ref().unwrap().key, "ENG");
        assert!(saved.projects[0].worktrees.inside && !saved.ui.show_gh);
        assert_eq!(saved.tickets[0].base.as_ref().unwrap().branch, "eng-51");
        assert_eq!(load_config().unwrap().sleep_after, None);
    }

    #[test]
    fn reads_a_local_board_folder_saved_in_site() {
        // As builds before `folder` wrote it, which they still read: the folder in `site`.
        let old = r#"{"projects":[{"name":"notes","repo":"/src/notes","tracker":{"provider":"local","site":"plans","key":"WP"}}]}"#;
        let (res, _) = read::<Saved>("local-site", old);
        let t = res.unwrap().projects[0].tracker.clone().unwrap();
        assert_eq!(
            (t.site.as_str(), t.folder.as_deref(), t.key.as_str()),
            ("", Some("plans"), "WP")
        );
        assert_eq!(t.board(Path::new("/src/notes")), Some(PathBuf::from("/src/notes/plans")));
        let json = serde_json::to_value(&t).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "provider": "local", "site": "plans", "folder": "plans", "key": "WP" })
        );
        assert_eq!(serde_json::from_value::<Tracker>(json).unwrap(), t);
        let unset = Tracker { folder: None, ..t.clone() };
        let reloaded: Tracker =
            serde_json::from_value(serde_json::to_value(&unset).unwrap()).unwrap();
        assert_eq!(reloaded.board(Path::new("/src/notes")), unset.board(Path::new("/src/notes")));
        // Other trackers keep their site, and write no folder.
        let jira = r#"{"provider":"jira","site":"https://example.atlassian.net","key":"ENG","account":"jira-1"}"#;
        let t: Tracker = serde_json::from_str(jira).unwrap();
        assert_eq!((t.site.as_str(), t.folder.as_deref()), ("https://example.atlassian.net", None));
        assert_eq!(serde_json::to_string(&t).unwrap(), jira);
    }

    #[test]
    fn keeps_a_file_that_isnt_json() {
        let (res, kept) = read::<Saved>("invalid", r#"{"projects": [}"#);
        assert!(res.unwrap_err().contains("line 1 column"));
        assert!(kept);
        let (res, kept) = read::<Config>("invalid-config", "{\"accounts\": [],}\n");
        assert!(res.is_err() && kept);
    }

    #[test]
    fn fills_in_missing_ui_prefs() {
        let (res, _) =
            read::<Saved>("ui", r#"{"projects":[{"name":"acme","repo":"/src/acme"}],"ui":{}}"#);
        let saved = res.unwrap();
        assert_eq!(saved.projects[0].name, "acme");
        let defaults = UiPrefs::default();
        assert_eq!(
            (
                saved.ui.sidebar_collapsed,
                saved.ui.show_jira,
                saved.ui.show_comments,
                saved.ui.show_gh
            ),
            (
                defaults.sidebar_collapsed,
                defaults.show_jira,
                defaults.show_comments,
                defaults.show_gh
            )
        );
        let some: UiPrefs = serde_json::from_str(r#"{"show_gh":false}"#).unwrap();
        assert!(!some.show_gh && some.show_jira);
    }

    #[test]
    fn remembers_github_readiness_and_drops_what_it_cant_read() {
        use crate::github::Gh;
        let mut ui = UiPrefs::default();
        assert!(!serde_json::to_string(&ui).unwrap().contains("github"));
        ui.github.insert("/src/acme".into(), Gh::Ready);
        ui.github.insert("/src/notes".into(), Gh::LoggedOut);
        let text = serde_json::to_string(&ui).unwrap();
        assert!(text.contains(r#""github":{"/src/acme":"ready","/src/notes":"logged_out"}"#));
        assert_eq!(serde_json::from_str::<UiPrefs>(&text).unwrap().github, ui.github);
        // A newer taskman's answer this one doesn't know, or another shape altogether.
        let newer =
            r#"{"github":{"/src/acme":"ready","/src/notes":"rate_limited","/src/web":{"at":1}}}"#;
        let read: UiPrefs = serde_json::from_str(newer).unwrap();
        assert_eq!(read.github, BTreeMap::from([("/src/acme".into(), Gh::Ready)]));
        let read: UiPrefs = serde_json::from_str(r#"{"github":["/src/acme"]}"#).unwrap();
        assert!(read.github.is_empty());
    }

    /// The state and config main saves for mock state (`tests/fixtures/state-main`, written by
    /// main's own save) load, and save back byte for byte: a sandbox-off user's files are as main
    /// left them, so main still reads them after a downgrade.
    #[test]
    fn main_state_saves_back_byte_for_byte() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/state-main");
        let tickets = std::fs::read(dir.join("tickets.json")).unwrap();
        let config = std::fs::read(dir.join("config.json")).unwrap();
        std::fs::create_dir_all(state_dir()).unwrap();
        std::fs::write(state_dir().join("tickets.json"), &tickets).unwrap();
        std::fs::write(config_path(), &config).unwrap();
        save(&load().unwrap()).unwrap();
        save_config(&load_config().unwrap()).unwrap();
        assert_eq!(std::fs::read(state_dir().join("tickets.json")).unwrap(), tickets);
        assert_eq!(std::fs::read(config_path()).unwrap(), config);
    }

    /// tickets.json and config.json as the first private build wrote them: its own serializer's
    /// output for mock state.
    #[test]
    fn loads_state_saved_by_the_first_build() {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/state-first-private-build");
        let saved: Saved = read_json(&dir.join("tickets.json")).unwrap();
        let config: Config = read_json(&dir.join("config.json")).unwrap();

        let names: Vec<_> = saved.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["acme", "web", "notes"]);
        assert!(saved.projects[1].collapsed && saved.projects[2].tracker.is_none());
        assert!(
            saved
                .projects
                .iter()
                .all(|p| p.closed_agents.is_empty() && p.worktrees == WorktreePrefs::default())
        );
        let tickets: Vec<_> = saved
            .tickets
            .iter()
            .map(|t| (t.key.as_str(), t.session_id.as_deref(), t.agent.as_deref()))
            .collect();
        assert_eq!(
            tickets,
            [
                ("ENG-52", Some("sid-52"), None),
                ("acme-lead", Some("sid-lead"), Some("lead")),
                ("WEB-7", None, None)
            ]
        );
        let eng = &saved.tickets[0];
        assert_eq!(eng.branch.as_deref(), Some("eng-52-login"));
        assert_eq!(eng.seen_gh.as_deref(), Some(&["c:7".to_string(), "r:9".to_string()][..]));
        assert!(saved.tickets.iter().all(|t| t.cli == Cli::Claude && t.base.is_none()));
        // Every ticket already had its project; nothing needs making up at startup.
        assert!(saved.tickets.iter().all(|t| saved.projects.iter().any(|p| p.repo == t.repo)));
        assert_eq!(saved.selected, 1);
        assert!(!saved.ui.show_comments && saved.ui.show_gh && !saved.ui.codex_explained);

        // Accounts already had ids: the Jira project names its account, the Linear one matches by
        // workspace.
        let ids: Vec<_> = config.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["jira-1", "linear-1"]);
        let tracker = |p: usize| saved.projects[p].tracker.as_ref().unwrap();
        assert_eq!(
            (config.account_for(tracker(0)), config.account_for(tracker(1))),
            (Some(0), Some(1))
        );
        assert!(config.auto_update);
        assert_eq!(config.prefix, crate::keys::Prefix::default());

        // Saved again, everything the first build wrote is kept.
        for (file, now) in [
            ("tickets.json", serde_json::to_value(&saved)),
            ("config.json", serde_json::to_value(&config)),
        ] {
            let before: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join(file)).unwrap()).unwrap();
            assert_kept(&before, &now.unwrap(), file);
        }
    }

    /// Every field in `before` has the same value in `after`, which may add fields.
    fn assert_kept(before: &Value, after: &Value, at: &str) {
        match (before, after) {
            (Value::Object(b), Value::Object(a)) => {
                for (k, v) in b {
                    assert_kept(v, a.get(k).unwrap_or(&Value::Null), &format!("{at}.{k}"));
                }
            }
            (Value::Array(b), Value::Array(a)) if b.len() == a.len() => {
                for (i, (b, a)) in b.iter().zip(a).enumerate() {
                    assert_kept(b, a, &format!("{at}[{i}]"));
                }
            }
            _ => assert_eq!(before, after, "{at}"),
        }
    }

    #[test]
    fn finds_an_agent_by_its_project_and_name() {
        let t = |key: &str, repo: &str, agent: Option<&str>| -> Ticket {
            serde_json::from_value(serde_json::json!({
                "key": key, "repo": repo, "cwd": repo, "agent": agent,
            }))
            .unwrap()
        };
        // Added while its project was called acme, which is called web now.
        let tickets = [
            t("acme-planner", "/src/web", Some("planner")),
            t("api-planner", "/src/api", Some("planner")),
            t("acme-lead", "/src/web", None),
        ];
        let web = Path::new("/src/web");
        assert_eq!(
            find_agent(&tickets, web, "Planner").map(|t| t.key.as_str()),
            Some("acme-planner")
        );
        assert_eq!(
            find_agent(&tickets, Path::new("/src/api"), "planner").map(|t| t.key.as_str()),
            Some("api-planner")
        );
        assert!(find_agent(&tickets, web, "lead").is_none(), "a ticket isn't an agent");
        assert_eq!(agent_key("Acme Web", "Release Notes"), "acme-web-release-notes");
    }

    #[test]
    fn refuses_a_second_instance() {
        let dir = scratch("lock");
        let first = lock_in(&dir).unwrap();
        let e = lock_in(&dir).err().unwrap();
        assert!(e.contains(&format!("already running (pid {})", std::process::id())), "{e}");
        drop(first);
        // A test forking a command meanwhile (git, in the worktree tests) shares the lock until
        // its child execs, which closes it there; so the lock can outlive `first` for a moment.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while lock_in(&dir).is_err() {
            assert!(std::time::Instant::now() < until, "the lock stayed held after it was dropped");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// A command asks whether taskman runs by the lock, which a taskman starting at that moment
    /// waits out rather than refuse to start.
    #[test]
    fn the_lock_says_whether_taskman_runs() {
        let dir = scratch("locked");
        assert!(!locked_in(&dir), "no lock file");
        let held = lock_in(&dir).unwrap();
        assert!(locked_in(&dir));
        drop(held);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while locked_in(&dir) {
            assert!(std::time::Instant::now() < until, "the lock stayed held after it was dropped");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // A command's probe, held as long as one could be, doesn't keep taskman from starting.
        use std::os::fd::AsRawFd;
        let probe = std::fs::File::open(dir.join("lock")).unwrap();
        // SAFETY: flock on a descriptor this test owns; it reads or writes no memory.
        assert_eq!(unsafe { libc::flock(probe.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) }, 0);
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(probe);
        });
        assert!(lock_in(&dir).is_ok());
        release.join().unwrap();
    }

    #[test]
    fn shell_variables_become_env_sources() {
        assert_eq!(env_source_from_shell("$JIRA_API_TOKEN"), "env:JIRA_API_TOKEN");
        assert_eq!(env_source_from_shell("${JIRA_API_TOKEN}"), "env:JIRA_API_TOKEN");
        assert_eq!(env_source_from_shell("$_x9"), "env:_x9");
        for kept in [
            "$(op read op://acme/jira/token)",
            "$FOO bar",
            "${FOO",
            "$FOO}",
            "${FOO}x",
            "${}",
            "$",
            "$9FOO",
            "$FOO-BAR",
            "${FOO:-bar}",
            "$$FOO",
            "env:$FOO",
            "jira-raw-secret",
            "env:JIRA_API_TOKEN",
            "cmd:echo $FOO",
            "",
        ] {
            assert_eq!(env_source_from_shell(kept), kept);
        }
    }

    /// Unknown fields, whatever their names and values, survive a load and a save in every struct
    /// of tickets.json and config.json.
    mod unknown_fields {
        use super::{Config, Extra, Saved, assert_kept};
        use proptest::prelude::*;
        use serde_json::{Value, json};

        fn value() -> impl Strategy<Value = Value> {
            let leaf = prop_oneof![
                Just(Value::Null),
                any::<bool>().prop_map(Value::from),
                any::<i64>().prop_map(Value::from),
                any::<u64>().prop_map(Value::from),
                any::<f64>()
                    .prop_filter("JSON has no NaN", |f| f.is_finite())
                    .prop_map(Value::from),
                ".{0,12}".prop_map(Value::from),
            ];
            leaf.prop_recursive(3, 16, 4, |inner| {
                prop_oneof![
                    prop::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
                    prop::collection::btree_map(".{0,8}", inner, 0..4)
                        .prop_map(|m| Value::Object(m.into_iter().collect())),
                ]
            })
        }

        /// Fields no build has, so none is read as a known one.
        fn fields() -> impl Strategy<Value = Extra> {
            prop::collection::btree_map("new_.{0,10}", value(), 0..3)
                .prop_map(|m| m.into_iter().collect())
        }

        fn add(to: &mut Value, fields: Extra) {
            to.as_object_mut().unwrap().extend(fields);
        }

        /// Loads `before` as the TUI does, saves it again and checks nothing in it was lost.
        fn round_trip<T: serde::de::DeserializeOwned + serde::Serialize>(before: &Value) {
            let loaded: T = serde_json::from_str(&before.to_string()).unwrap();
            let after: Value =
                serde_json::from_slice(&serde_json::to_vec_pretty(&loaded).unwrap()).unwrap();
            assert_kept(before, &after, "");
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            #[test]
            fn in_tickets_json(
                top in fields(), project in fields(), tracker in fields(), closed in fields(),
                worktrees in fields(), ticket in fields(), base in fields(), pending in fields(),
                ui in fields(),
            ) {
                let mut saved = json!({
                    "projects": [{
                        "name": "acme", "repo": "/src/acme",
                        "tracker": {"provider": "jira", "site": "https://example.atlassian.net", "key": "ENG"},
                        "closed_agents": [{"name": "lead", "session_id": "sid-1"}],
                        "worktrees": {"branch": "{tracker}"},
                    }],
                    "tickets": [{
                        "key": "ENG-52", "repo": "/src/acme", "cwd": "/src/acme",
                        "base": {"key": "ENG-51", "branch": "eng-51"},
                        "pending_worktree": {"error": "fetch failed"},
                    }],
                    "ui": {},
                });
                add(&mut saved, top);
                let p = &mut saved["projects"][0];
                add(p, project);
                add(&mut p["tracker"], tracker);
                add(&mut p["closed_agents"][0], closed);
                add(&mut p["worktrees"], worktrees);
                let t = &mut saved["tickets"][0];
                add(t, ticket);
                add(&mut t["base"], base);
                add(&mut t["pending_worktree"], pending);
                add(&mut saved["ui"], ui);
                round_trip::<Saved>(&saved);
            }

            #[test]
            fn in_config_json(top in fields(), account in fields()) {
                let mut config = json!({
                    "accounts": [{"id": "jira-1", "provider": "jira", "site": "https://example.atlassian.net",
                                  "email": "dev@example.com", "token": "env:JIRA_API_TOKEN"}],
                    "sleep_after": null,
                });
                add(&mut config, top);
                add(&mut config["accounts"][0], account);
                round_trip::<Config>(&config);
            }
        }
    }

    mod shell_variables {
        use super::env_source_from_shell;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(256))]

            #[test]
            fn a_name_becomes_env(name in "[A-Za-z_][A-Za-z0-9_]{0,30}") {
                prop_assert_eq!(env_source_from_shell(&format!("${name}")), format!("env:{name}"));
                prop_assert_eq!(env_source_from_shell(&format!("${{{name}}}")), format!("env:{name}"));
            }

            #[test]
            fn anything_else_is_kept(token in ".{0,30}") {
                let name = token.strip_prefix("${").and_then(|t| t.strip_suffix('}'))
                    .or_else(|| token.strip_prefix('$'));
                let is_var = name.is_some_and(|n| {
                    !n.is_empty()
                        && !n.starts_with(|c: char| c.is_ascii_digit())
                        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                });
                if !is_var {
                    prop_assert_eq!(env_source_from_shell(&token), token);
                }
            }

            /// Strings near the shape of a variable, which a fully random one rarely is.
            #[test]
            fn near_misses_are_kept(token in r"\$\{?[A-Za-z0-9_ ${}()=:-]{0,12}\}?") {
                let out = env_source_from_shell(&token);
                prop_assert!(out == token || out.starts_with("env:"), "{}", out);
                if let Some(name) = out.strip_prefix("env:") {
                    let (bare, braced) = (format!("${name}"), format!("${{{name}}}"));
                    prop_assert!(token == bare || token == braced, "{}", token);
                    prop_assert!(!name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()));
                    prop_assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
                }
            }
        }
    }

    #[test]
    fn token_commands() {
        let secs = std::time::Duration::from_secs;
        assert_eq!(resolve_token("cmd:echo ' tok '", secs(10)), Ok("tok".into()));
        assert_eq!(
            resolve_token("cmd:echo locked >&2; exit 1", secs(10)),
            Err("the token command failed: locked; see Storing a token in taskman's guide".into())
        );
        assert_eq!(
            resolve_token("cmd:true", secs(10)),
            Err("the token command printed no token; see Storing a token in taskman's guide".into())
        );
        let slow = resolve_token("cmd:sleep 10; echo tok", secs(1)).unwrap_err();
        assert!(slow.starts_with("the token command didn't finish within 1s"), "{slow}");
        let raw = resolve_token("lin_api_raw", secs(1)).unwrap_err();
        assert!(raw.contains("env:VAR or cmd:COMMAND") && !raw.contains("lin_api_raw"), "{raw}");
    }

    /// Terminal on macOS starts bash as a login shell, which skips ~/.bashrc and reads the first
    /// of its login files there is; a new ~/.bash_profile would hide ~/.profile.
    #[test]
    fn bash_on_macos_is_told_the_file_it_reads() {
        let home = scratch("bash-home");
        assert_eq!(bash_file(false, &home), "~/.bashrc");
        assert_eq!(bash_file(true, &home), "~/.bash_profile", "none yet");
        std::fs::write(home.join(".profile"), "").unwrap();
        assert_eq!(bash_file(true, &home), "~/.profile");
        assert_eq!(bash_file(false, &home), "~/.bashrc");
        std::fs::write(home.join(".bash_login"), "").unwrap();
        assert_eq!(bash_file(true, &home), "~/.bash_login");
        // One that can't be read is passed over, as the manual says (unless run as root, which
        // can read anything).
        use std::os::unix::fs::PermissionsExt;
        let profile = home.join(".bash_profile");
        std::fs::write(&profile, "").unwrap();
        std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o000)).unwrap();
        // SAFETY: geteuid only returns this process's effective user id.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(bash_file(true, &home), "~/.bash_login");
        }
        std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(bash_file(true, &home), "~/.bash_profile");
        // A folder by that name isn't one.
        std::fs::remove_file(&profile).unwrap();
        std::fs::create_dir(&profile).unwrap();
        assert_eq!(bash_file(true, &home), "~/.bash_login");
    }

    /// The service starts taskman through a login shell, which reads its login files only.
    #[test]
    fn the_service_is_told_the_login_file() {
        let home = scratch("login-home");
        assert_eq!(login_file("/bin/zsh", &home, None), "~/.zprofile");
        assert_eq!(login_file("/usr/bin/bash", &home, None), "~/.bash_profile", "none yet");
        std::fs::write(home.join(".profile"), "").unwrap();
        assert_eq!(login_file("/bin/bash", &home, None), "~/.profile");
        for shell in ["/bin/sh", "/usr/bin/dash", "/usr/bin/ksh"] {
            assert_eq!(login_file(shell, &home, None), "~/.profile", "{shell}");
        }
        assert_eq!(login_file("/usr/bin/yash", &home, None), "~/.yash_profile");
        let zdotdir = Path::new("/home/tester/.config/zsh");
        assert_eq!(login_file("/bin/zsh", &home, Some(zdotdir)), "~/.config/zsh/.zprofile");
        assert_eq!(login_file("/bin/bash", &home, Some(zdotdir)), "~/.profile", "zsh's only");
        assert_eq!(login_file("/bin/zsh", &home, Some(Path::new("zsh"))), "~/.zprofile");
        let store_home = super::home();
        assert_eq!(
            login_file("/bin/zsh", &home, Some(&store_home)),
            "~/.zprofile",
            "ZDOTDIR=$HOME"
        );
    }

    /// In the service, the error names the file its shell reads and how to restart it; outside,
    /// the user's shell's file and a new terminal, as before.
    #[test]
    fn an_unset_variable_in_the_service_says_where_it_reads_them() {
        let home = scratch("unset-home");
        let prefix = crate::keys::prefix();
        assert_eq!(
            unset_error("JIRA_API_TOKEN", Some("/bin/zsh"), "/bin/zsh", &home, None),
            format!(
                "JIRA_API_TOKEN isn't set in taskman's background service: add export \
                 JIRA_API_TOKEN=… to ~/.zprofile, which the service reads as it starts through \
                 zsh, then quit taskman ({prefix} q) and run taskman attach"
            )
        );
        // fish's user: the service runs /bin/sh, whatever their shell, so that's what's named.
        let fish = unset_error("X", Some("/bin/sh"), "/usr/bin/fish", &home, None);
        assert!(fish.contains("to ~/.profile, which the service reads as it starts through sh,"));
        let bash = unset_error("X", Some("/bin/bash"), "/bin/bash", &home, None);
        assert!(
            bash.contains("to ~/.bash_profile, which the service reads as it starts through bash,")
        );
        assert_eq!(
            unset_error("X", None, "/bin/zsh", &home, None),
            unset("X", "/bin/zsh", bash_file(cfg!(target_os = "macos"), &home))
        );
    }

    #[test]
    fn an_unset_variable_says_where_to_set_it() {
        let e = unset("JIRA_API_TOKEN", "/bin/zsh", "~/.bashrc");
        assert_eq!(
            e,
            "JIRA_API_TOKEN isn't set in the shell taskman started from: add export JIRA_API_TOKEN=… to ~/.zshrc, then open a new terminal and start taskman there"
        );
        assert_eq!(unset("JIRA_API_TOKEN", "/bin/zsh", "~/.bash_profile"), e);
        assert!(unset("X", "/bin/bash", "~/.profile").contains("export X=… to ~/.profile,"));
        assert!(unset("X", "/usr/bin/bash", "~/.bashrc").contains("export X=… to ~/.bashrc,"));
        let other = "to your shell's startup file (~/.zshrc for zsh, ~/.bash_profile for bash),";
        assert!(unset("X", "/usr/local/bin/fish", "~/.bash_profile").contains(other));
        let other = "to your shell's startup file (~/.zshrc for zsh, ~/.bashrc for bash),";
        assert!(unset("X", "", "~/.bashrc").contains(other));
        let read = resolve_token("env:TASKMAN_TEST_UNSET_TOKEN", std::time::Duration::from_secs(1));
        assert!(read.unwrap_err().starts_with("TASKMAN_TEST_UNSET_TOKEN isn't set"));
    }

    #[test]
    fn keychain_sources() {
        assert!(is_token_source("keychain:jira-1"));
        assert!(!is_token_source("keychain:"));
        assert!(!is_token_source("keychain:two words"));
        assert_eq!(short_source("keychain:jira-1"), "keychain");
        // No stub yet: none is found, and no real keychain is asked.
        let none = resolve_token("keychain:jira-1", std::time::Duration::from_secs(1)).unwrap_err();
        assert!(none.ends_with("isn't installed"), "{none}");
        crate::keychain::stub();
        crate::keychain::Keychain::os().store("jira-1", "ATATT-mock").unwrap();
        let a = Account {
            id: "jira-1".into(),
            provider: Provider::Jira,
            site: String::new(),
            email: "dana@example.com".into(),
            token: "keychain:jira-1".into(),
            extra: Default::default(),
        };
        assert_eq!(a.resolve_token(), Ok("ATATT-mock".into()));
        assert_eq!(a.label(), "dana@example.com · keychain");
    }

    #[test]
    fn keeps_dont_create_across_a_reload() {
        let project = |worktrees| Project {
            name: "acme".into(),
            repo: "/src/acme".into(),
            tracker: None,
            collapsed: false,
            closed_agents: Vec::new(),
            closed_tickets: Vec::new(),
            worktrees,
            github_account: None,
            sandboxed: false,
            sandbox_readable: Vec::new(),
            sandbox_hosts: Vec::new(),
            sandbox_links: Vec::new(),
            message_board: false,
            extra: Default::default(),
        };
        let reload = |p: Project| {
            let saved = Saved { projects: vec![p], ..Default::default() };
            let back: Saved =
                serde_json::from_slice(&serde_json::to_vec_pretty(&saved).unwrap()).unwrap();
            back.projects[0].worktrees.clone()
        };
        let off = WorktreePrefs { create: Some(false), ..Default::default() };
        assert!(!reload(project(off.clone())).creates());
        assert_eq!(reload(project(off)).create, Some(false));
        // The default isn't written, and a project saved without it creates.
        assert!(reload(project(WorktreePrefs::default())).creates());
        let old: Saved =
            serde_json::from_str(r#"{"projects":[{"name":"acme","repo":"/src/acme"}]}"#).unwrap();
        assert!(old.projects[0].worktrees.creates());
    }

    #[test]
    fn picks_accounts_by_id_then_site_then_sole() {
        let acc = |id: &str, provider, site: &str| Account {
            id: id.into(),
            provider,
            site: site.into(),
            email: String::new(),
            token: "env:X".into(),
            extra: Default::default(),
        };
        let mut c = Config {
            accounts: vec![
                acc("jira-1", Provider::Jira, "https://a.atlassian.net"),
                acc("linear-1", Provider::Linear, "acme"),
            ],
            ..Default::default()
        };
        let t = |provider, site: &str, account: Option<&str>| Tracker {
            provider,
            site: site.into(),
            key: String::new(),
            folder: None,
            account: account.map(Into::into),
            extra: Default::default(),
        };
        // sole Jira account, any site
        assert_eq!(c.account_for(&t(Provider::Jira, "b.atlassian.net", None)), Some(0));
        assert_eq!(c.account_for(&t(Provider::Linear, "acme", None)), Some(1));
        // another workspace's key won't do
        assert_eq!(c.account_for(&t(Provider::Linear, "other", None)), None);
        c.accounts.push(acc("linear-2", Provider::Linear, "other"));
        assert_eq!(c.account_for(&t(Provider::Linear, "third", Some("linear-2"))), Some(2));
        assert_eq!(c.next_id(Provider::Linear), "linear-3");
    }

    #[test]
    fn updates_install_unless_turned_off() {
        let old: Config = serde_json::from_str(r#"{"accounts":[]}"#).unwrap();
        assert!(old.auto_update);
        assert!(Config::default().auto_update);
        let off: Config = serde_json::from_str(r#"{"accounts":[],"auto_update":false}"#).unwrap();
        assert!(!off.auto_update);
    }

    #[test]
    fn sleep_settings_default_to_an_hour_and_no_limit() {
        let old: Config = serde_json::from_str(r#"{"accounts":[]}"#).unwrap();
        assert_eq!((old.sleep_after, old.max_awake), (Some(SLEEP_AFTER), None));
        let set: Config =
            serde_json::from_str(r#"{"accounts":[],"sleep_after":null,"max_awake":4}"#).unwrap();
        assert_eq!((set.sleep_after, set.max_awake), (None, Some(4)));
        let saved = serde_json::to_string(&Config::default()).unwrap();
        assert!(saved.contains(r#""sleep_after":3600"#), "{saved}");
    }

    /// A limit on a CLI's usage is none unless set, and isn't written while it's none; the cap in
    /// dollars that an earlier taskman saved is read as it was.
    #[test]
    fn a_usage_limit_is_none_unless_set() {
        let old: Config = serde_json::from_str(r#"{"accounts":[],"claude_cap_usd":500}"#).unwrap();
        assert_eq!((Cli::Claude.limit(&old), old.claude_cap()), (None, Some(500_000_000)));
        assert!(!serde_json::to_string(&Config::default()).unwrap().contains("limit_percent"));
        let set: Config =
            serde_json::from_str(r#"{"accounts":[],"codex_limit_percent":80}"#).unwrap();
        assert_eq!((Cli::Claude.limit(&set), Cli::Codex.limit(&set)), (None, Some(80)));
        assert!(serde_json::to_string(&set).unwrap().contains(r#""codex_limit_percent":80"#));
        // Each CLI has its own, and a percent that isn't one is no limit.
        for cli in Cli::ALL {
            let mut config = Config::default();
            cli.set_limit(&mut config, Some(70));
            let other = Cli::ALL.into_iter().find(|c| *c != cli).unwrap();
            assert_eq!((cli.limit(&config), other.limit(&config)), (Some(70), None));
            for odd in [0, 101, 255] {
                cli.set_limit(&mut config, Some(odd));
                assert_eq!(cli.limit(&config), None, "{odd}");
            }
            cli.set_limit(&mut config, None);
            assert!(!serde_json::to_string(&config).unwrap().contains(cli.limit_key()));
        }
    }

    /// A limit in the config file that isn't a whole number from 1 to 100 is no limit, and known
    /// to be odd so taskman can say so: never a file that can't be read, which would stop
    /// taskman from starting.
    #[test]
    fn a_limit_that_is_not_a_percent_is_none_and_the_config_still_loads() {
        for cli in Cli::ALL {
            let key = cli.limit_key();
            // 300 and the most a u64 holds would each be a percent if cut down to a byte.
            let odd = [
                r#""80""#,
                "80.5",
                "80.0",
                "256",
                "300",
                "18446744073709551615",
                "-1",
                "0",
                "101",
                "true",
                "[80]",
                "{}",
            ];
            for value in odd {
                let json = format!(r#"{{"accounts":[],"{key}":{value},"scrollback":3000}}"#);
                let config: Config = serde_json::from_str(&json).unwrap_or_else(|e| {
                    panic!("{key} as {value} stopped the config from loading: {e}")
                });
                assert_eq!((cli.limit(&config), cli.limit_odd(&config)), (None, true), "{value}");
                assert_eq!(config.odd_limits(), [key]);
                // The rest of the file is read, and the value stays as written until General is
                // next saved, which takes it out.
                assert_eq!(config.scrollback, 3000);
                let saved = serde_json::to_string(&config).unwrap();
                assert!(saved.contains(&format!(r#""{key}":{value}"#)), "{saved}");
                let mut config = config;
                config.drop_odd_limits();
                assert!(config.odd_limits().is_empty());
                assert!(!serde_json::to_string(&config).unwrap().contains(key));
                assert_eq!(config.scrollback, 3000);
            }
            for (value, limit) in [("1", Some(1)), ("80", Some(80)), ("100", Some(100))] {
                let json = format!(r#"{{"accounts":[],"{key}":{value}}}"#);
                let config: Config = serde_json::from_str(&json).unwrap();
                assert_eq!((cli.limit(&config), cli.limit_odd(&config)), (limit, false));
            }
            // Missing or null is no limit, and nothing odd.
            for json in [r#"{"accounts":[]}"#.to_string(), format!(r#"{{"{key}":null}}"#)] {
                let config: Config = serde_json::from_str(&json).unwrap();
                assert_eq!((cli.limit(&config), cli.limit_odd(&config)), (None, false), "{json}");
            }
            // The key is the one the config file has.
            let mut config = Config::default();
            cli.set_limit(&mut config, Some(80));
            let saved = serde_json::to_string(&config).unwrap();
            assert!(saved.contains(&format!(r#""{key}":80"#)), "{saved}");
            config.drop_odd_limits();
            assert_eq!(cli.limit(&config), Some(80), "a limit that is one stays");
        }
    }

    /// A config from before the layout setting opens the sidebar, and so does a value this build
    /// doesn't know: neither stops the config from loading. What's saved is read back.
    #[test]
    fn the_layout_is_read_leniently_and_saved_by_name() {
        let load = |json: &str| -> Config {
            serde_json::from_str(json)
                .unwrap_or_else(|e| panic!("{json} stopped the config from loading: {e}"))
        };
        assert_eq!(load(r#"{"theme":"dark"}"#).layout, Layout::Sidebar);
        assert_eq!(load(r#"{"layout":"tiles"}"#).layout, Layout::Tiles);
        assert_eq!(load(r#"{"layout":" Tiles "}"#).layout, Layout::Tiles);
        for odd in [r#""grid""#, "1", "null", "[]", "{}"] {
            let config = load(&format!(r#"{{"layout":{odd},"theme":"dark"}}"#));
            assert_eq!(config.layout, Layout::Sidebar, "{odd}");
            assert_eq!(config.theme, crate::theme::Setting::Dark, "{odd}");
        }
        let config = Config { layout: Layout::Tiles, ..Config::default() };
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains(r#""layout":"tiles""#), "{saved}");
        assert_eq!(load(&saved).layout, Layout::Tiles);
    }

    /// The cap's amount and its reset day are read as leniently as the percent: a value that
    /// isn't one is no cap, or the first of the month, and known to be odd, and the config
    /// file still loads. Each on its own: an odd day leaves the cap in use.
    #[test]
    fn a_cap_or_reset_day_that_is_not_one_is_not_set_and_the_config_still_loads() {
        let load = |json: &str| -> Config {
            serde_json::from_str(json)
                .unwrap_or_else(|e| panic!("{json} stopped the config from loading: {e}"))
        };
        // 2000000000 is more dollars than an amount holds (`spend::micros`).
        for value in [r#""500""#, r#""$500""#, "0", "-1", "2000000000", "true", "[500]", "{}"] {
            let json =
                format!(r#"{{"claude_cap_usd":{value},"claude_cap_day":15,"theme":"dark"}}"#);
            let config = load(&json);
            assert_eq!((config.claude_cap(), config.cap_day()), (None, 15), "{value}");
            assert_eq!(config.odd_limits(), ["claude_cap_usd"], "{value}");
            assert_eq!(config.theme, crate::theme::Setting::Dark);
            let saved = serde_json::to_string(&config).unwrap();
            assert!(saved.contains(&format!(r#""claude_cap_usd":{value}"#)), "{saved}");
            let mut config = config;
            config.drop_odd_limits();
            assert!(config.odd_limits().is_empty());
            let saved = serde_json::to_string(&config).unwrap();
            assert!(!saved.contains("claude_cap_usd") && saved.contains(r#""claude_cap_day":15"#));
        }
        // 271 would be the 15th if cut down to a byte.
        let odd_days = [
            r#""15""#,
            "256",
            "271",
            "-1",
            "0",
            "32",
            "15.5",
            "18446744073709551615",
            "true",
            "[15]",
        ];
        for value in odd_days {
            let json = format!(r#"{{"claude_cap_usd":500,"claude_cap_day":{value}}}"#);
            let config = load(&json);
            assert_eq!((config.claude_cap(), config.cap_day()), (Some(500_000_000), 1), "{value}");
            assert_eq!(config.odd_limits(), ["claude_cap_day"], "{value}");
            let mut config = config;
            config.drop_odd_limits();
            let saved = serde_json::to_string(&config).unwrap();
            assert!(!saved.contains("claude_cap_day") && saved.contains("claude_cap_usd"));
        }
        // Every odd one is named, the percents first.
        let all = load(
            r#"{"claude_limit_percent":"80","codex_limit_percent":250,"claude_cap_usd":"500","claude_cap_day":"15"}"#,
        );
        assert_eq!(
            all.odd_limits(),
            ["claude_limit_percent", "codex_limit_percent", "claude_cap_usd", "claude_cap_day"]
        );
        // What's a value is read as one, and missing or null is not set with nothing odd.
        for (json, cap, on) in [
            (r#"{"claude_cap_usd":500,"claude_cap_day":15}"#, Some(500_000_000), 15),
            (r#"{"claude_cap_usd":499.5,"claude_cap_day":1}"#, Some(499_500_000), 1),
            (r#"{"claude_cap_usd":0.01,"claude_cap_day":31}"#, Some(10_000), 31),
            (r#"{"claude_cap_usd":null,"claude_cap_day":null}"#, None, 1),
            (r#"{}"#, None, 1),
        ] {
            let mut config = load(json);
            assert_eq!((config.claude_cap(), config.cap_day()), (cap, on), "{json}");
            assert!(config.odd_limits().is_empty(), "{json}");
            config.drop_odd_limits();
            assert_eq!((config.claude_cap(), config.cap_day()), (cap, on), "{json}");
        }
        // Set from Settings: the amount as dollars, and the first of the month not written.
        let mut config = Config::default();
        config.set_claude_cap(Some(600_000_000));
        config.set_cap_day(31);
        let saved = serde_json::to_string(&config).unwrap();
        assert!(saved.contains(r#""claude_cap_usd":600.0,"claude_cap_day":31"#), "{saved}");
        config.set_claude_cap(None);
        config.set_cap_day(1);
        assert!(!serde_json::to_string(&config).unwrap().contains("claude_cap"));
    }

    #[test]
    fn scrollback_defaults_to_ten_thousand_rows() {
        let old: Config = serde_json::from_str(r#"{"accounts":[]}"#).unwrap();
        assert_eq!(old.scrollback, SCROLLBACK);
        assert_eq!(Config::default().scrollback, 10_000);
        let set: Config = serde_json::from_str(r#"{"accounts":[],"scrollback":2000}"#).unwrap();
        assert_eq!(set.scrollback, 2000);
        let saved = serde_json::to_string(&set).unwrap();
        assert!(saved.contains(r#""scrollback":2000"#), "{saved}");
    }

    #[test]
    fn prefix_defaults_to_ctrl_a() {
        use crate::keys::Prefix;
        let old: Config = serde_json::from_str(r#"{"accounts":[]}"#).unwrap();
        assert_eq!(old.prefix, Prefix::CtrlA);
        let b: Config = serde_json::from_str(r#"{"accounts":[],"prefix":"ctrl+b"}"#).unwrap();
        assert_eq!(b.prefix, Prefix::CtrlB);
        assert!(serde_json::to_string(&b).unwrap().contains(r#""prefix":"ctrl+b""#));
        // A typo doesn't stop taskman starting.
        let typo: Config = serde_json::from_str(r#"{"accounts":[],"prefix":"ctlr+b"}"#).unwrap();
        assert_eq!(typo.prefix, Prefix::CtrlA);
    }

    #[test]
    fn tickets_default_to_claude() {
        let old: Ticket =
            serde_json::from_str(r#"{"key":"ENG-52","repo":"/r","cwd":"/r"}"#).unwrap();
        assert_eq!(old.cli, Cli::Claude);
        assert!(!serde_json::to_string(&old).unwrap().contains("cli"));
        let codex = Ticket { cli: Cli::Codex, ..old };
        let back: Ticket = serde_json::from_str(&serde_json::to_string(&codex).unwrap()).unwrap();
        assert_eq!(back.cli, Cli::Codex);
        assert_eq!(Cli::from_label("Codex"), Cli::Codex);
        assert_eq!(back.base, None);
        assert!(!serde_json::to_string(&back).unwrap().contains("base"));
        let stacked = Ticket {
            base: Some(Base {
                key: "ENG-51".into(),
                branch: "eng-51-login".into(),
                extra: Default::default(),
            }),
            ..back
        };
        let back: Ticket = serde_json::from_str(&serde_json::to_string(&stacked).unwrap()).unwrap();
        assert_eq!(back.base, stacked.base);
        let prefs: UiPrefs = serde_json::from_str(
            r#"{"sidebar_collapsed":false,"show_jira":true,"show_comments":true,"show_gh":true}"#,
        )
        .unwrap();
        assert!(!prefs.codex_explained);
    }

    #[test]
    fn agents_keep_an_optional_role() {
        let old: Ticket = serde_json::from_str(
            r#"{"key":"acme-tester","repo":"/r","cwd":"/r","agent":"tester"}"#,
        )
        .unwrap();
        assert_eq!(old.role, None);
        assert!(!serde_json::to_string(&old).unwrap().contains("role"));
        let tester = Ticket { role: Some("Test PRs against their tickets".into()), ..old };
        let back: Ticket = serde_json::from_str(&serde_json::to_string(&tester).unwrap()).unwrap();
        assert_eq!(back.role.as_deref(), Some("Test PRs against their tickets"));
        // Closed agents saved before roles, and one closed before its session had an id.
        let closed: ClosedAgent =
            serde_json::from_str(r#"{"name":"tester","session_id":"abc"}"#).unwrap();
        assert_eq!((closed.role, closed.cli), (None, Cli::Claude));
        let early: ClosedAgent =
            serde_json::from_str(r#"{"name":"tester","role":"Test PRs"}"#).unwrap();
        assert_eq!((early.session_id.as_str(), early.role.as_deref()), ("", Some("Test PRs")));
    }

    #[test]
    fn slugs_session_names() {
        assert_eq!(slug("My Project"), "my-project");
        assert_eq!(slug("  spike: auth!! "), "spike-auth");
        assert_eq!(slug("--"), "");
    }

    fn ticket(key: &str, repo: &str) -> Ticket {
        serde_json::from_value(serde_json::json!({ "key": key, "repo": repo, "cwd": repo }))
            .unwrap()
    }

    fn project(name: &str, repo: &str) -> Project {
        serde_json::from_value(serde_json::json!({ "name": name, "repo": repo })).unwrap()
    }

    #[test]
    fn names_a_session_by_its_key_unless_another_project_has_it() {
        let alpha = ticket("WP-1", "/src/alpha");
        let mut projects = vec![project("Alpha Web", "/src/alpha"), project("beta", "/src/beta")];
        let mut all =
            vec![alpha.clone(), ticket("WP-2", "/src/beta"), ticket("ENG-52", "/src/alpha")];
        assert_eq!(session_name(&alpha, &projects, &all, &[]), "WP-1");
        all.push(ticket("wp-1", "/src/beta"));
        assert_eq!(session_name(&alpha, &projects, &all, &[]), "alpha-web/WP-1");
        assert_eq!(session_name(&all[3], &projects, &all, &[]), "beta/wp-1");
        assert_eq!(session_name(&all[2], &projects, &all, &[]), "ENG-52");
        // A project that's gone: its folder's name.
        projects.remove(0);
        assert_eq!(session_name(&alpha, &projects, &all, &[]), "alpha/WP-1");
    }

    #[test]
    fn qualifies_session_names_by_folder_when_project_names_slug_alike() {
        let projects = [
            project("alpha web", "/src/one"),
            project("alpha-web", "/src/two"),
            project("beta", "/src/b"),
        ];
        let all =
            [ticket("WP-1", "/src/one"), ticket("WP-1", "/src/two"), ticket("WP-1", "/src/b")];
        let names: Vec<String> =
            all.iter().map(|t| session_name(t, &projects, &all, &[])).collect();
        let id = |repo: &str| repo_hash(Path::new(repo))[..4].to_string();
        assert_eq!(
            names,
            [
                format!("alpha-web-{}/WP-1", id("/src/one")),
                format!("alpha-web-{}/WP-1", id("/src/two")),
                "beta/WP-1".into()
            ]
        );
        assert_ne!(names[0], names[1]);
        // Stable: the same folder gets the same name at every start.
        assert_eq!(session_name(&all[0], &projects, &all, &[]), names[0]);

        // A running session already has the name (its project was "beta" when it started, and has
        // been renamed since): the next one up.
        let renamed = [project("gamma", "/src/one"), project("beta", "/src/b")];
        let pair = [ticket("WP-1", "/src/one"), ticket("WP-1", "/src/b")];
        assert_eq!(
            session_name(&pair[1], &renamed, &pair, &["beta/WP-1"]),
            format!("beta-{}/WP-1", id("/src/b"))
        );
        assert_eq!(
            session_name(&pair[1], &renamed, &pair, &["BETA/wp-1"]),
            format!("beta-{}/WP-1", id("/src/b"))
        );
        // Even the plain key, when a running session has it.
        let alone = [ticket("ENG-52", "/src/b")];
        assert_eq!(session_name(&alone[0], &renamed, &alone, &["ENG-52"]), "beta/ENG-52");
    }

    #[test]
    fn finds_the_sessions_ticket() {
        let all = vec![
            ticket("WP-1", "/src/alpha"),
            ticket("WP-1", "/src/beta"),
            ticket("ENG-52", "/src/alpha"),
        ];
        let find = |key: &str, repo: Option<&str>| {
            session_ticket(&all, key, repo.map(Path::new)).map(|t| &t.repo)
        };
        assert_eq!(find("WP-1", Some("/src/beta")), Some(&PathBuf::from("/src/beta")));
        assert_eq!(find("WP-1", Some("/src/gamma")), None);
        // A session an older taskman started says only its key: enough while it's unique.
        assert_eq!(find("ENG-52", None), Some(&PathBuf::from("/src/alpha")));
        assert_eq!(find("WP-1", None), None);
    }

    #[test]
    fn keeps_status_files_per_project() {
        let dir = Path::new("/state/status");
        let alpha = status_file_in(dir, Path::new("/src/alpha"), "WP-1");
        let other = status_file_in(dir, Path::new("/home/you/alpha"), "WP-1");
        assert!(alpha.to_string_lossy().starts_with("/state/status/alpha-"), "{}", alpha.display());
        assert_eq!(alpha.file_name().unwrap(), "WP-1.json");
        // Folders with the same name in different places are different projects.
        assert_ne!(alpha.parent(), other.parent());
        assert_eq!(alpha, status_file_in(dir, Path::new("/src/alpha"), "WP-1"));
        // Where older versions wrote them.
        assert_eq!(legacy_status_file_in(dir, "WP-1"), Path::new("/state/status/WP-1.json"));
        assert_eq!(
            legacy_status_file_in(dir, "acme lead"),
            Path::new("/state/status/acme_lead.json")
        );
    }

    #[test]
    fn compares_sites_by_host() {
        assert!(same_site("https://example.atlassian.net/", "example.atlassian.net"));
        assert!(!same_site("https://example.atlassian.net", "https://y.atlassian.net"));
    }

    fn jira(id: &str, token: &str) -> Account {
        Account {
            id: id.into(),
            provider: Provider::Jira,
            site: "example.atlassian.net".into(),
            email: "you@example.com".into(),
            token: token.into(),
            extra: Default::default(),
        }
    }

    #[test]
    fn shortens_token_sources() {
        assert_eq!(short_source("env:JIRA_API_TOKEN"), "env:JIRA_API_TOKEN");
        assert_eq!(
            short_source("cmd:security find-generic-password -a you -s taskman-jira -w"),
            "cmd:security"
        );
        assert_eq!(short_source("cmd:  /usr/local/bin/op read op://acme/jira/token"), "cmd:op");
        assert_eq!(short_source("cmd:"), "cmd:");
        assert_eq!(jira("jira-1", "cmd:pass show acme/jira").label(), "you@example.com · cmd:pass");
        // Saved as typed by an older version: the token itself, which no picker may show.
        assert_eq!(
            jira("jira-1", "ATATT3xFfGF0-raw-secret").label(),
            "you@example.com · token saved in config (fix in Settings)"
        );
        let linear = Account {
            id: "linear-1".into(),
            provider: Provider::Linear,
            site: "acme".into(),
            email: String::new(),
            token: "env:LINEAR_API_KEY_ACME".into(),
            extra: Default::default(),
        };
        assert_eq!(linear.label(), "acme · env:LINEAR_API_KEY_ACME");
    }

    #[test]
    fn says_who_an_account_is() {
        let linear = |site: &str| Account {
            provider: Provider::Linear,
            site: site.into(),
            email: String::new(),
            ..jira("linear-1", "env:LINEAR_API_KEY")
        };
        assert_eq!(jira("jira-1", "env:JIRA_API_TOKEN").who(), "you@example.com");
        let nobody = Account { email: String::new(), ..jira("jira-1", "env:JIRA_API_TOKEN") };
        assert_eq!(nobody.who(), "Jira");
        assert_eq!(linear("acme").who(), "acme");
        assert_eq!(linear("").who(), "Linear");
    }

    #[test]
    fn tells_apart_accounts_with_the_same_short_label() {
        let a = jira("jira-1", "cmd:security find-generic-password -a you -s taskman-jira -w");
        let b = jira("jira-2", "cmd:security find-generic-password -a you -s taskman-jira2 -w");
        let c = jira("jira-3", "env:JIRA_API_TOKEN");
        let d = jira("jira-4", "env:JIRA_API_TOKEN");
        assert_eq!(
            account_labels(&[&a, &b, &c, &d]),
            [
                "you@example.com · cmd:security find-generic-password -a you -s taskman-jira -w",
                "you@example.com · cmd:security find-generic-password -a you -s taskman-jira2 -w",
                "you@example.com · env:JIRA_API_TOKEN (jira-3)",
                "you@example.com · env:JIRA_API_TOKEN (jira-4)",
            ]
        );
        // Without a clash, short labels.
        assert_eq!(
            account_labels(&[&a, &c]),
            ["you@example.com · cmd:security", "you@example.com · env:JIRA_API_TOKEN"]
        );
        // Two tokens saved as typed are told apart by id, never by what they hold.
        let (e, f) = (jira("jira-5", "raw-secret-one"), jira("jira-6", "raw-secret-two"));
        let labels = account_labels(&[&e, &f]);
        assert_eq!(
            labels,
            [
                "you@example.com · token saved in config (fix in Settings) (jira-5)",
                "you@example.com · token saved in config (fix in Settings) (jira-6)",
            ]
        );
        assert!(labels.iter().all(|l| !l.contains("secret")));
    }

    #[test]
    fn xdg_folders_are_full_paths_only() {
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(xdg_path(None), None);
        // Each would put taskman's folder in the folder it's run from.
        assert_eq!(xdg_path(os("")), None);
        assert_eq!(xdg_path(os("state")), None);
        assert_eq!(xdg_path(os("./state")), None);
        assert_eq!(xdg_path(os("/home/tester/.state")), Some(PathBuf::from("/home/tester/.state")));
    }

    #[test]
    fn a_save_writes_through_a_link_and_keeps_the_files_mode() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = scratch("link");
        let real = dir.join("dotfiles/config.json");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "{}").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.join("config.json");
        std::os::unix::fs::symlink("dotfiles/config.json", &link).unwrap();
        write_atomic(&link, br#"{"format":1}"#).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink(), "the link was replaced");
        assert_eq!(std::fs::read_to_string(&real).unwrap(), r#"{"format":1}"#);
        assert_eq!(mode(&real), 0o600, "the file's mode changed");
        // A mode of the user's choosing carries over too, and no temporary file is left.
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&real, b"{}").unwrap();
        assert_eq!(mode(&real), 0o640);
        let names = |d: &Path| {
            let mut v: Vec<_> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(&dir.join("dotfiles")), ["config.json"]);
        assert_eq!(names(&dir), ["config.json", "dotfiles"]);
        // A new file is the user's alone, whatever the umask; a link to a file that isn't there
        // yet makes it there.
        write_atomic(&dir.join("new.json"), b"{}").unwrap();
        assert_eq!(mode(&dir.join("new.json")), 0o600);
        let dangling = dir.join("dangling.json");
        std::os::unix::fs::symlink(dir.join("dotfiles/later.json"), &dangling).unwrap();
        write_atomic(&dangling, b"{}").unwrap();
        assert!(std::fs::symlink_metadata(&dangling).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(dir.join("dotfiles/later.json")).unwrap(), "{}");
        // A loop of links is written over as it was before, rather than followed forever.
        let (a, b) = (dir.join("a.json"), dir.join("b.json"));
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        write_atomic(&a, b"{}").unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "{}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
