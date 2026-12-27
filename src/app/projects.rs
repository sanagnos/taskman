//! Projects in Settings: the new-project form and a project's settings (its tracker, the account
//! it signs in with, the project or team its tickets are in, and how its tickets' worktrees are
//! made), saving them, and adding, updating and deleting a project. Both forms sign in first: a new
//! account's fields are part of them, and once the account can sign in, the form lists what it can
//! see to pick the ticket prefix from (`Choices`).

use super::accounts::{account_defaults, not_saved, offers_file, stored_error, takes_pasted};
use super::add_form::{NO_WORKTREE, example_key};
use super::folders;
use super::forms::{Check, List};
use super::sync::Msg;
use super::ticket::Added;
use super::{App, Field, Form, FormKind, Mode, Remote, SettingsItem};
use crate::keychain::{self, Keychain};
use crate::store::{self, Account, Cli, Config, Project, Provider, Tracker, WorktreePrefs};
use crate::tracker::{self, Choice, Client};
use crate::{clone, gh_auth, github, local, ticket_key, untrusted, util, worktree};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The Account picker's entry for creating one.
const NEW_ACCOUNT: &str = "+ new account";

/// The fields a sign-in is typed in: the list waits until focus leaves them, so it isn't asked
/// for on every key.
const SIGN_IN_FIELDS: [&str; 6] = ["Site", "Workspace", "Email", "Keep in", "Token", "Read from"];

/// Choices listed under the Project or Team field while it's focused.
const CHOICES_SHOWN: usize = 5;

/// A project's own GitHub account, among those gh is logged into (`Project::github_account`).
const GH_ACCOUNT: &str = "gh account";

/// How long what gh listed is shown before Settings asks it again, as focus comes to the row: it
/// checks each account with GitHub. A failure is asked again sooner.
const GH_ACCOUNTS_KEPT: Duration = Duration::from_secs(60);
const GH_ACCOUNTS_FAILED_KEPT: Duration = Duration::from_secs(10);

/// What gh last listed as its accounts on a host, and when; kept on show while it's asked again.
#[derive(Default)]
pub(super) struct GhAccounts {
    pub(super) at: Option<Instant>,
    got: Option<Result<Vec<gh_auth::Account>, String>>,
    pub(super) listing: bool,
}

/// What a project form's account can see to pick the ticket prefix from: Jira's projects or
/// Linear's teams, listed in the background once it can sign in.
pub(super) struct Choices {
    /// The sign-in they were listed with; any change to it drops them.
    asked: SignIn,
    /// Matches the listing's reply (`Msg::Choices`) to it, so a late one is dropped.
    id: u64,
    /// None while they're being listed.
    got: Option<Result<Vec<Choice>, String>>,
    /// The keys the field's list shows, in its order: what ↑/↓ highlights.
    shown: Vec<String>,
}

/// A project form's sign-in: its tracker's site and the account's credentials, saved or typed.
#[derive(Clone, PartialEq)]
struct SignIn {
    provider: Provider,
    /// As saved: Jira's `https://host`, Linear's workspace.
    site: String,
    email: String,
    /// Where the token is read from, or empty when it was pasted (`pasted`).
    source: String,
    /// A token pasted into the form, not in the keychain yet.
    pasted: Option<String>,
}

/// Tracker, its site, account and ticket prefix: the fields the add-project and settings forms
/// share. A new account's own fields are among them, shown while the account is "+ new account".
fn tracker_fields(app: &App) -> Vec<Field> {
    let trackers = std::iter::once("None")
        .chain(Provider::ALL.map(Provider::label))
        .map(String::from)
        .collect();
    let mut fields = vec![
        Field::choice("Tracker", trackers, "None", ""),
        Field::text("Site", "", ""),
        Field::text("Workspace", "", ""),
        Field::text(
            "Tickets folder",
            local::FOLDER,
            "in the project folder; each subfolder is a column, made if missing",
        ),
        Field::choice("Account", vec![NEW_ACCOUNT.into()], NEW_ACCOUNT, ""),
    ];
    fields.extend(app.new_account_fields());
    fields.extend(["Project", "Team", "Ticket prefix"].map(|label| Field::text(label, "", "")));
    fields
}

/// Shows a project form's tracker fields once a tracker is picked: its site, its account (with a
/// new one's own fields), and its prefix; and its worktree settings only when it has tickets to
/// make them for (a tracker) in a `git` repository. Hidden fields keep their values, so picking
/// None and back loses nothing. `sandboxes`: the project has sandboxed sessions
/// (`App::sandboxes`).
pub(super) fn show_project_rows(
    form: &mut Form,
    git: bool,
    config: &Config,
    keychain: Option<&Keychain>,
    sandboxes: bool,
) {
    let on = form.value("Sandbox") == SANDBOX_ON;
    let provider = tracker_from_form(form).map(|t| t.provider);
    let tracker = provider.is_some();
    let board = provider.is_some_and(Provider::has_board);
    let site_field = provider.and_then(Provider::site_field);
    let prefix_field = provider.map(Provider::prefix_field);
    let account = provider.is_some_and(Provider::needs_account);
    let new = account && form.field("Account").is_some_and(|f| f.chosen_id().is_none());
    let saved = form.field("Account").is_some_and(|f| f.choices.len() > 1);
    let file = offers_file(form);
    // A sandboxed session works in a clone of its ticket's repository: none without git or a
    // tracker (agents aren't sandboxed), nor off Linux, where the jail doesn't run. Shown in
    // every unit test, so the screens draw the same on any system.
    let sandbox = (cfg!(target_os = "linux") || cfg!(test)) && tracker && git;
    for f in &mut form.fields {
        f.hidden = match f.label {
            "Site" | "Workspace" => site_field != Some(f.label),
            "Account" => !account,
            "Email" | "Token" | "Read from" => !new,
            // One choice while the keychain check hasn't answered: nothing to pick.
            "Keep in" => !new || f.choices.len() < 2,
            "Tickets folder" => !board,
            "Project" | "Team" | "Ticket prefix" => prefix_field != Some(f.label),
            "New tickets" | "Branch" | "Folder" => !(tracker && git),
            GH_ACCOUNT => !(git || provider == Some(Provider::Github)),
            "Sandbox" => !sandbox,
            // Its sandboxed sessions go by them, whatever new ones start as.
            ALSO_READABLE | ALSO_REACHABLE => !(sandbox && (on || sandboxes)),
            _ => false,
        };
        match f.label {
            "Tracker" => {
                f.hint = provider
                    .map_or(
                        "none: agents only · ←/→ to connect a tracker (Jira, Linear, Local files, GitHub Issues) for tickets",
                        Provider::hint,
                    )
                    .into();
            }
            "Site" | "Workspace" => {
                let typed_in = Provider::ALL.into_iter().find(|p| p.site_field() == Some(f.label));
                f.hint = typed_in.map_or("", Provider::site_hint).into();
            }
            "Ticket prefix" => {
                // Hidden unless it's typed.
                f.hint = provider.unwrap_or(Provider::Local).prefix_hint().into();
            }
            "Account" if new && saved => {
                f.hint = format!("{} ←/→ for a saved account.", not_saved(file));
            }
            "Account" if new => f.hint = not_saved(file).into(),
            "Account" => f.hint = "←/→ to pick, or + new account".into(),
            "Sandbox" => f.hint = sandbox_hint(on),
            ALSO_READABLE => {
                f.hint = "folders its sessions may read too, as ~/path or /path, separated by \
                          commas; never the project's checkout"
                    .into();
            }
            ALSO_REACHABLE => {
                f.hint = "hosts its sessions' commands may reach, by full name or address, \
                          separated by commas; with a port, only that one (git.example.com:8443)"
                    .into();
            }
            _ => {}
        }
    }
    if let Some(p) = provider.filter(|_| new) {
        let site = form.value(site_field.unwrap_or("Site"));
        account_defaults(form, p, &site, config, keychain);
    }
}

/// The tracker the form describes, without its account; None when Tracker is None.
pub(super) fn tracker_from_form(form: &Form) -> Option<Tracker> {
    let provider = Provider::ALL.into_iter().find(|p| p.label() == form.value("Tracker"))?;
    let (site, folder) = if provider.has_board() {
        (String::new(), Some(form.value("Tickets folder").trim_matches('/').to_string()))
    } else if let Some(field) = provider.site_field() {
        (provider.site_from_input(form.value(field)), None)
    } else {
        // Read from the project's remotes as it's saved (`github_site`).
        (String::new(), None)
    };
    Some(Tracker {
        provider,
        site,
        folder,
        key: form.value(provider.prefix_field()).to_uppercase(),
        account: None,
        extra: Default::default(),
    })
}

/// The choices listed for the form's sign-in, once they're in; an empty list too.
fn listed(form: &Form) -> Option<&[Choice]> {
    match &form.choices.as_ref()?.got {
        Some(Ok(list)) => Some(list),
        _ => None,
    }
}

/// The choice the prefix field picks: the one highlighted in its list, the one whose key is typed,
/// or the only one what's typed matches.
fn picked(form: &Form, field: &Field) -> Option<String> {
    let list = listed(form)?;
    if let Some(at) = field.list.at {
        return form.choices.as_ref()?.shown.get(at).cloned();
    }
    let typed = field.value.trim();
    if typed.is_empty() || list.iter().any(|c| c.key.eq_ignore_ascii_case(typed)) {
        return None;
    }
    match tracker::choosing(list, typed)[..] {
        [one] => Some(one.key.clone()),
        _ => None,
    }
}

/// Puts the choice the prefix field at `i` picks into it, as its value, before the form is saved;
/// with `highlighted`, only one highlighted, as focus leaves it: leaving picks nothing by itself.
fn take_pick(form: &mut Form, i: usize, highlighted: bool) {
    if highlighted && form.fields[i].list.at.is_none() {
        return;
    }
    if let Some(key) = picked(form, &form.fields[i]) {
        let f = &mut form.fields[i];
        f.value = key;
        (f.list.at, f.list.top) = (None, 0);
    }
}

/// The prefix field's hint, and its list of what the account can see while it's focused: the
/// choices what's typed matches, with the highlighted one, or what the listing is doing.
/// `signs_in` says the form has a sign-in to list them with, before they're asked for.
fn choice_rows(form: &mut Form, signs_in: bool) {
    let Some(provider) = tracker_from_form(form).map(|t| t.provider) else { return };
    if !provider.lists_choices() {
        return;
    }
    let label = provider.prefix_field();
    let Some(i) = form.fields.iter().position(|f| f.label == label) else { return };
    let focused = form.focus == i;
    let what = format!("{}s", label.to_lowercase());
    let typed = form.fields[i].value.trim().to_uppercase();
    let example = "ENG for ENG-12";
    let mut list =
        List { at: form.fields[i].list.at, top: form.fields[i].list.top, ..List::default() };
    let mut shown = Vec::new();
    let hint = match form.choices.as_ref().map(|c| &c.got) {
        None if signs_in => format!("the {} its tickets are in ({example})", label.to_lowercase()),
        None => format!("listed once taskman can sign in; or type its key ({example})"),
        Some(None) => {
            list.lines = vec![format!("Listing the {what} this account can see…")];
            format!("the {} its tickets are in; or type its key ({example})", label.to_lowercase())
        }
        Some(Some(Err(e))) => format!(
            "Couldn't list the {what}: {}. Type its key ({example}) to save without the list, or fix the sign-in above.",
            untrusted::line(e)
        ),
        Some(Some(Ok(all))) if all.is_empty() => {
            format!("This account can't see any {what}: type its key ({example})")
        }
        Some(Some(Ok(all))) => {
            // A key that's listed shows them all, to pick another from.
            let exact = all.iter().any(|c| c.key == typed);
            let found = tracker::choosing(all, if exact { "" } else { &typed });
            shown = found.iter().map(|c| c.key.clone()).collect();
            // A window of them, and a line saying how many more when they don't all fit.
            list.focused_lines =
                found.len().min(CHOICES_SHOWN) + usize::from(found.len() > CHOICES_SHOWN);
            if focused && !found.is_empty() {
                let key_w = found.iter().map(|c| util::width(&c.key)).max().unwrap_or(0);
                list.window(found.len(), CHOICES_SHOWN, |i| {
                    let c = found[i];
                    format!("{}  {}", util::pad(&c.key, key_w), untrusted::line(&c.name))
                });
            }
            // The same focused or not, so a long name doesn't wrap onto another row as the focus
            // comes; the keys say ↑/↓ picks another.
            match all.iter().find(|c| c.key == typed) {
                Some(c) => untrusted::line(&c.name),
                None if typed.is_empty() => format!(
                    "↑/↓ to pick one of the {} {what} this account can see, or type to narrow",
                    all.len()
                ),
                None if found.is_empty() => {
                    format!("none of the {what} this account can see; Enter saves {typed} as typed")
                }
                None => "↑/↓ to pick, or type to narrow; its key is the ticket prefix".into(),
            }
        }
    };
    if let Some(c) = form.choices.as_mut() {
        c.shown = shown;
    }
    let f = &mut form.fields[i];
    f.hint = hint;
    f.list = list;
}

/// Why the prefix typed isn't one the account can see, when the list says so; None when it's
/// listed, empty, or there's no list to go by.
fn unlisted(form: &Form, t: &Tracker) -> Option<String> {
    let all = listed(form).filter(|l| !l.is_empty())?;
    if t.key.is_empty() || all.iter().any(|c| c.key == t.key) {
        return None;
    }
    let what = format!("{}s", t.provider.prefix_field().to_lowercase());
    Some(format!(
        "{} isn't one of the {} {what} this account can see. Pick one from the list, or press Enter again to save anyway.",
        t.key,
        all.len()
    ))
}

/// A Jira site with no project whose key is the prefix.
fn no_project(t: &Tracker) -> String {
    format!(
        "{} has no {} project {}. It's the letters before the number in ticket keys (ENG in ENG-12). Fix it, or press Enter again to save anyway.",
        store::site_host(&t.site),
        t.provider.label(),
        t.key
    )
}

/// `Jira's`, but `Local files'`.
fn possessive(name: &str) -> String {
    if name.ends_with('s') { format!("{name}'") } else { format!("{name}'s") }
}

/// Whether the project has a message board (`posts`).
const BOARD: &str = "Posts";
const BOARD_OFF: &str = "Off";
const BOARD_ON: &str = "On";
const BOARD_HINT: &str = "On: this project's sessions, and you, can leave each other short posts \
     with taskman posts; a session's decision asks you first";
pub(super) const SANDBOX_OFF: &str = "Off";
pub(super) const SANDBOX_ON: &str = "On";
const ALSO_READABLE: &str = "Also readable";
const ALSO_REACHABLE: &str = "Also reachable";

/// The Sandbox row's hint, off and on.
impl App {
    /// The known entries of Claude Code's folder that rest on its rules alone for project `repo`'s
    /// sessions: those it lacked at taskman's start (`look_at_config`) or, since, when the
    /// project's offer was answered, and at the start of each of its sessions still running, each
    /// once, in that order.
    pub(super) fn config_absent(&self, repo: &Path) -> Vec<String> {
        let running = (self.tickets.iter())
            .filter(|tv| tv.t.repo == repo && tv.session.as_ref().is_some_and(|s| !s.exited()));
        let mut out: Vec<String> = Vec::new();
        let lists =
            self.offer_absent.get(repo).into_iter().chain(running.map(|tv| &tv.config_absent));
        for name in lists.flatten() {
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
        out
    }
}

/// The Sandbox row's hint, followed by the known entries Claude Code's folder lacked at
/// taskman's start or when the project's offer was answered since, or when a session of it still
/// running started (`App::config_absent`):
/// what a session or the host makes there meanwhile, an IDE's `ide/` included, rests on Claude
/// Code's rules alone for those sessions.
fn note_config_absent(form: &mut Form, absent: &[String]) {
    if absent.is_empty() {
        return;
    }
    // Filled in only on Linux, where sessions can be sandboxed.
    #[cfg(target_os = "linux")]
    let names: Vec<String> = absent.iter().map(|n| crate::sandbox::offer::shown(n)).collect();
    #[cfg(not(target_os = "linux"))]
    let names = absent.to_vec();
    let folder = store::tilde(&store::Cli::Claude.home());
    if let Some(f) = form.fields.iter_mut().find(|f| f.label == "Sandbox") {
        f.hint = format!(
            "{} · Not in {folder} when taskman started or last asked about it, or when a \
             session still running started: {}. What's made there meanwhile, by a \
             session or an IDE, its sessions can read and write under Claude Code's rules alone \
             (Bash can't see the folder); turning Sandbox on (off first, if it's on) offers to \
             make them",
            f.hint,
            names.join(", ")
        );
    }
}

/// The Sandbox row's hint, followed by the toolchain folders the project's last sandboxed start
/// left out of its cage, with why (`App::left_out`).
fn note_left_out(form: &mut Form, left: &[(PathBuf, String)]) {
    if left.is_empty() {
        return;
    }
    let said: Vec<String> =
        left.iter().map(|(p, why)| format!("{}, as {why}", store::tilde(p))).collect();
    if let Some(f) = form.fields.iter_mut().find(|f| f.label == "Sandbox") {
        f.hint = format!("{} · Not shown to its sessions: {}", f.hint, said.join("; "));
    }
}

/// The Sandbox row's hint, followed by what its closed tickets' clones are (`App::closed_clones`),
/// with Sandbox on or off.
#[cfg(target_os = "linux")]
fn note_closed_clones(form: &mut Form, said: Option<String>) {
    if let Some(said) = said
        && let Some(f) = form.fields.iter_mut().find(|f| f.label == "Sandbox")
    {
        f.hint = format!("{} · {said}", f.hint);
    }
}

fn sandbox_hint(on: bool) -> String {
    let switch = format!("{} S restarts one the other way", crate::keys::prefix());
    if on {
        format!(
            "new sessions run sandboxed, as the Add form says by default; {switch}. A sandboxed \
             session works in a clone of its own, in taskman's sandbox and Claude Code's: its \
             commands write only there and in its own /tmp and caches, see only parts of your home \
             folder, reach only the hosts below, and can't push. Plugins and MCP servers are off. \
             Your own hooks run outside Claude Code's sandbox, though in taskman's, and can read \
             and run the clone's files"
        )
    } else {
        format!(
            "new sessions do what your Claude settings allow, as the Add form says by default; \
             {switch} · On: new sessions work in a clone of their own, in taskman's sandbox and \
             Claude Code's"
        )
    }
}

const BESIDE: &str = "Beside the repo";
const INSIDE: &str = "Inside, like Claude";
const CREATE_FOR_NEW: &str = "Create one";
/// Hints for the project settings' Worktrees fields: an example of each, or what's wrong.
pub(super) fn worktree_hints(form: &mut Form, repo: &Path) {
    let tracker = tracker_from_form(form);
    let key = example_key(tracker.as_ref());
    let provider = tracker.as_ref().map(|t| t.provider);
    let branch = form.value("Branch");
    let inside = form.value("Folder") == INSIDE;
    let branch_hint = match worktree::check_format(&branch) {
        Err(e) => e,
        Ok(()) => {
            let own_name = provider.map(|p| p.example_branch(&key)).unwrap_or_default();
            let example = worktree::branch_name(&branch, provider, &key, "Fix login", &own_name);
            let own = if branch.contains(worktree::TRACKER) {
                format!(" ({} own)", possessive(provider.map_or("tracker", |p| p.label())))
            } else {
                String::new()
            };
            format!("e.g. {example}{own}")
        }
    };
    let format = if inside { worktree::INSIDE } else { worktree::BESIDE };
    let ignored = if inside { ", ignored locally" } else { "" };
    let folder_hint =
        format!("e.g. {}{ignored}", store::tilde(&worktree::folder_path(format, repo, &key)));
    let new_hint = "the Add form's default; change it per ticket there".to_string();
    for (label, hint) in
        [("New tickets", new_hint), ("Branch", branch_hint), ("Folder", folder_hint)]
    {
        if let Some(f) = form.fields.iter_mut().find(|f| f.label == label) {
            f.hint = hint;
        }
    }
}

/// The "Also reachable" hosts as typed, each checked (`sandbox::host`).
#[cfg(target_os = "linux")]
fn hosts_from_form(form: &Form) -> Result<Vec<String>, String> {
    (crate::sandbox::entries(&form.value(ALSO_REACHABLE)).iter())
        .map(|h| crate::sandbox::host(h).map_err(|e| format!("{ALSO_REACHABLE}: {e}")))
        .collect()
}

/// The Sessions section of a project's settings, as `submit_project` takes it.
#[derive(Default)]
struct Sandbox {
    on: bool,
    readable: Vec<String>,
    hosts: Vec<String>,
}

/// The Worktrees section of a project's settings, keeping only what differs from the defaults.
fn worktree_prefs_from_form(form: &Form) -> Result<WorktreePrefs, String> {
    let branch = form.value("Branch");
    worktree::check_format(&branch)?;
    let create = form.value("New tickets") != NO_WORKTREE;
    Ok(WorktreePrefs {
        create: (!create).then_some(false),
        branch: (branch != worktree::TRACKER).then_some(branch),
        inside: form.value("Folder") == INSIDE,
        extra: Default::default(),
    })
}

/// The repository a GitHub Issues tracker saves as its site: the one gh uses in the folder, read
/// from its remotes; or why there's none.
fn github_site(repo: &Path) -> Result<String, String> {
    match github::default_repo(repo) {
        Some(r) => Ok(crate::github_issues::Repo::site(&r.host, &r.name)),
        None if github::main_checkout(repo).is_none() => Err(
            "GitHub Issues needs a git repository with a GitHub remote, and this folder isn't a git repository; pick another tracker".into(),
        ),
        None => Err(
            "GitHub Issues reads the repository from the project's GitHub remote, and it has none; add one (git remote add origin URL) or pick another tracker".into(),
        ),
    }
}

/// What the disk says of a folder asked for as a project (`look`), so that what needs only
/// taskman's memory (`new_project`) can be told apart from what can hang.
#[derive(Clone, Debug)]
pub(crate) struct Looked {
    /// The folder the project is for: the main checkout of the repository the folder is in, else
    /// the folder itself. Resolved, and never as typed: git of taskman's runs only in folders
    /// whose paths are as resolved, which the guard on it compares as they are (`clone::allowed`).
    pub repo: PathBuf,
    /// Whether it's a repository.
    pub git: bool,
    /// Its git folders, resolved, which a `.git` link or file can put anywhere.
    git_folders: Vec<PathBuf>,
}

/// Looks at the folder `path`, as the project form does: a git that takes too long says the
/// folder is in no repository. Runs git, and changes nothing.
fn look(path: &Path) -> Result<Looked, String> {
    look_at(path, |p| Ok(github::main_checkout(p)))
}

/// `look`, for a folder a request names: a git that isn't done within `limit` is an error. The
/// rest of the look has no limit, as nothing can stop a call to a file system that hangs.
pub(crate) fn look_within(path: &Path, limit: Duration) -> Result<Looked, String> {
    look_at(path, |p| {
        github::main_checkout_within(p, limit).map_err(|_| {
            format!(
                "git didn't answer in time about {}; check the repository's git config, or try again",
                crate::untrusted::path(p)
            )
        })
    })
}

pub(super) fn look_at(
    path: &Path,
    main: impl FnOnce(&Path) -> Result<Option<PathBuf>, String>,
) -> Result<Looked, String> {
    let shown = crate::untrusted::path(path);
    let path = std::fs::canonicalize(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{shown} isn't there"),
        _ => format!("couldn't resolve {shown}: {e}"),
    })?;
    let main = main(&path)?;
    let git = main.is_some();
    let repo = match main {
        // Resolved again, so that what's checked and shown is the folder itself: a path cut at a
        // line break (`main_checkout_within`) can be a link to another one.
        Some(repo) => std::fs::canonicalize(&repo).map_err(|e| {
            format!(
                "couldn't resolve {}, where git says the repository of {shown} is: {e}",
                crate::untrusted::path(&repo)
            )
        })?,
        None if path.is_dir() => path,
        None => return Err(format!("{shown} isn't a folder")),
    };
    let git_folders = crate::git::project_git_folders(&repo).unwrap_or_default();
    let git_folders = git_folders.iter().map(|f| crate::status::real(f)).collect();
    Ok(Looked { repo, git, git_folders })
}

/// Whether the folder looked at can be a new project beside `projects`, called `name`, or after
/// its folder when None: its folder and name. Looks at nothing on disk but taskman's own state.
pub(super) fn new_project(
    projects: &[Project],
    at: &Looked,
    name: Option<&str>,
) -> Result<NewProject, NotNew> {
    let repo = &at.repo;
    for folder in std::iter::once(repo).chain(&at.git_folders) {
        crate::clone::apart(folder).map_err(NotNew::Clone)?;
    }
    already_a_project(projects, repo)?;
    let taken = |name: &str| projects.iter().any(|p| p.name == name);
    let name = match name {
        Some(name) if taken(name) => return Err(name_taken(name)),
        Some(name) => name.to_string(),
        None => {
            let name = store::project_name(repo);
            if taken(&name) {
                format!("{name} ({})", store::tilde(repo.parent().unwrap_or(repo)))
            } else {
                name
            }
        }
    };
    Ok(NewProject { repo: repo.clone(), name })
}

fn already_a_project(projects: &[Project], repo: &Path) -> Result<(), NotNew> {
    match projects.iter().find(|p| p.repo == repo) {
        Some(p) => Err(NotNew::Already(format!(
            "{} is already a project ({})",
            store::tilde(repo),
            p.name
        ))),
        None => Ok(()),
    }
}

/// A folder that passed the checks for a new project (`App::check_new_project`), and what the
/// project will be called. Added as it is (`App::add_new_project`), so what was checked, or shown
/// to the user, is what's added, whatever its path leads to by then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NewProject {
    pub repo: PathBuf,
    pub name: String,
}

/// Why a folder can't be a new project, each saying it as the project form does. Apart, as
/// `Already` names another project, which not everyone who asks may be told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotNew {
    /// The folder is a project already.
    Already(String),
    /// Another project has the name asked for.
    NameTaken(String),
    /// The folder isn't there, or isn't one.
    Folder(String),
    /// The folder, or its git folders, are at, in or around a sandboxed session's clone.
    Clone(String),
}

impl std::fmt::Display for NotNew {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (NotNew::Already(why)
        | NotNew::NameTaken(why)
        | NotNew::Folder(why)
        | NotNew::Clone(why)) = self;
        f.write_str(why)
    }
}

/// The agent a new project starts with (`App::add_new_project`).
pub(super) struct FirstAgent<'a> {
    pub name: &'a str,
    pub cli: Cli,
    pub role: Option<String>,
}

pub(super) fn name_taken(name: &str) -> NotNew {
    NotNew::NameTaken(format!("Another project is already called {name}"))
}

pub(crate) fn expand_tilde(s: &str) -> PathBuf {
    match s.strip_prefix("~") {
        Some(rest) => store::home().join(rest.trim_start_matches('/')),
        None => PathBuf::from(s),
    }
}

impl App {
    pub(super) fn new_project_form(&self) -> Box<Form> {
        let repo = std::env::current_dir()
            .ok()
            .and_then(|d| github::main_checkout(&d))
            .filter(|r| !self.projects.iter().any(|p| &p.repo == r))
            .map(|p| store::tilde(&p))
            .unwrap_or_default();
        let mut fields = vec![folders::field(repo)];
        fields.extend(tracker_fields(self));
        let mut form = Form::new(FormKind::Project, "New project", fields);
        self.refresh_accounts(&mut form, None);
        show_project_rows(&mut form, false, &self.config, self.keychain.as_ref(), false);
        Box::new(form)
    }

    pub(super) fn project_settings_form(&self, p: usize) -> Box<Form> {
        let proj = &self.projects[p];
        let mut fields = vec![Field::text("Name", proj.name.clone(), "shown in the sidebar")];
        fields.extend(tracker_fields(self));
        let wt = &proj.worktrees;
        let create = if wt.creates() { CREATE_FOR_NEW } else { NO_WORKTREE };
        fields.push(
            Field::choice(
                "New tickets",
                vec![CREATE_FOR_NEW.into(), NO_WORKTREE.into()],
                create,
                "",
            )
            .under("Worktrees"),
        );
        fields.push(Field::presets("Branch", &worktree::BRANCH_PRESETS, wt.branch_format()));
        let folder = if wt.inside { INSIDE } else { BESIDE };
        fields.push(Field::choice("Folder", vec![BESIDE.into(), INSIDE.into()], folder, ""));
        fields.push(Field::choice(GH_ACCOUNT, vec![], "", "").under("GitHub"));
        let on = if proj.sandboxed { SANDBOX_ON } else { SANDBOX_OFF };
        let choices = vec![SANDBOX_OFF.into(), SANDBOX_ON.into()];
        fields.push(Field::choice("Sandbox", choices, on, "").under("Sessions"));
        fields.push(Field::text(ALSO_READABLE, proj.sandbox_readable.join(", "), ""));
        fields.push(Field::text(ALSO_REACHABLE, proj.sandbox_hosts.join(", "), ""));
        let board = if proj.message_board { BOARD_ON } else { BOARD_OFF };
        let choices = vec![BOARD_OFF.into(), BOARD_ON.into()];
        fields.push(Field::choice(BOARD, choices, board, BOARD_HINT).under("Message board"));
        let mut form = Form::new(FormKind::ProjectSettings(p), "Project", fields);
        let n = self.tickets.iter().filter(|tv| tv.t.repo == proj.repo).count();
        let gh = self.gh(&proj.repo);
        // Read on every open, so a `gh repo set-default` since shows. The gh account's host comes
        // with it, or with no git for a folder that isn't a repository; else it's read once the
        // row is focused (`gh_host`), not on every move here. Not with the form for NoRemote: a
        // GitHub Enterprise host gh isn't logged into says that too.
        let here = (gh == github::Gh::Ready).then(|| github::default_repo(&proj.repo)).flatten();
        if gh == github::Gh::Ready || gh == github::Gh::NotGit {
            form.gh_host = Some(gh_auth::host_from(here.as_ref().map(|r| r.host.as_str()), proj));
        }
        self.fill_gh_accounts(&mut form, p);
        let pr = match gh {
            github::Gh::Ready => match here {
                Some(r) if r.several => {
                    format!(
                        "PR panel: on · {}, through gh\nseveral remotes; run gh repo set-default in the repo to change",
                        r.name
                    )
                }
                Some(r) => format!("PR panel: on · {}, through gh", r.name),
                None => "PR panel: on, through gh".to_string(),
            },
            _ => format!("No PR panel: {}", self.no_pr_panel(&proj.repo)),
        };
        let pr = match self.gh_unanswered(&proj.repo) {
            Some(why) => format!("{pr}\n{why}"),
            None => pr,
        };
        form.note = Some(format!(
            "{} · {n} session{}\n{pr}",
            store::tilde(&proj.repo),
            if n == 1 { "" } else { "s" }
        ));
        let current = proj.tracker.clone();
        match &current {
            Some(t) => {
                form.set("Tracker", t.provider.label());
                if t.provider.has_board() {
                    form.set("Tickets folder", t.folder.clone().unwrap_or_default());
                } else if let Some(field) = t.provider.site_field() {
                    form.set(field, t.provider.site_for_input(&t.site));
                }
                form.set(t.provider.prefix_field(), t.key.clone());
            }
            None => form.set("Tracker", "None"),
        }
        self.refresh_accounts(&mut form, current.as_ref());
        show_project_rows(
            &mut form,
            gh != github::Gh::NotGit,
            &self.config,
            self.keychain.as_ref(),
            self.sandboxes(proj),
        );
        worktree_hints(&mut form, &proj.repo);
        note_left_out(&mut form, self.left_out.get(&proj.repo).map_or(&[], Vec::as_slice));
        note_config_absent(&mut form, &self.config_absent(&proj.repo));
        #[cfg(target_os = "linux")]
        note_closed_clones(&mut form, self.closed_clones(&proj.repo));
        let signs_in = self.sign_in(&form).is_some();
        choice_rows(&mut form, signs_in);
        Box::new(form)
    }

    /// Whether project `p` has sandboxed sessions, or makes its new ones so.
    pub(super) fn sandboxes(&self, p: &store::Project) -> bool {
        p.sandboxed || self.tickets.iter().any(|tv| tv.t.repo == p.repo && self.sandboxed(&tv.t))
    }

    /// The folder a project form is for, and the project's name: the one being edited, or the
    /// folder typed, None when it can't be resolved.
    fn form_folder(&self, form: &Form) -> (Option<PathBuf>, String) {
        match form.kind {
            FormKind::ProjectSettings(p) => {
                (Some(self.projects[p].repo.clone()), self.projects[p].name.clone())
            }
            _ => {
                let path = expand_tilde(&form.value("Path"));
                // Git looks at no folder as typed: one that can't be resolved has no remote.
                let repo = look(&path).ok().map(|at| at.repo);
                let name = store::project_name(repo.as_deref().unwrap_or(&path));
                (repo, name)
            }
        }
    }

    /// After a key in a project form, where `label` was focused before it and `before` is its
    /// place: the accounts for the tracker and site, a suggested prefix, the rows shown, and the
    /// list of what the account can see, asked for once it can sign in.
    pub(super) fn project_form_changed(&mut self, form: &mut Form, label: &str, before: usize) {
        // Leaving the prefix field takes what it picks.
        let prefix = tracker_from_form(form).map(|t| t.provider.prefix_field());
        if before != form.focus && form.fields.get(before).map(|f| f.label) == prefix {
            take_pick(form, before, true);
        }
        if matches!(label, "Path" | "Tracker" | "Site" | "Workspace") {
            self.refresh_accounts(form, None);
        }
        // A saved account picked brings its site, when none is typed yet.
        if label == "Account"
            && let Some(t) = tracker_from_form(form)
            && let Some(field) = t.provider.site_field()
            && form.value(field).is_empty()
            && let Some(id) = form.field("Account").and_then(Field::chosen_id)
            && let Some(a) = self.config.accounts.iter().find(|a| a.id == id)
        {
            form.set(field, t.provider.site_for_input(&a.site));
        }
        if matches!(label, "Tracker" | "Tickets folder") {
            self.suggest_prefix(form);
        }
        let git = match form.kind {
            FormKind::ProjectSettings(p) => self.gh(&self.projects[p].repo) != github::Gh::NotGit,
            _ => false,
        };
        let sandboxes = match form.kind {
            FormKind::ProjectSettings(p) => self.sandboxes(&self.projects[p]),
            _ => false,
        };
        show_project_rows(form, git, &self.config, self.keychain.as_ref(), sandboxes);
        if let FormKind::ProjectSettings(p) = form.kind {
            worktree_hints(form, &self.projects[p].repo);
            let left = self.left_out.get(&self.projects[p].repo);
            note_left_out(form, left.map_or(&[], Vec::as_slice));
            let absent = self.config_absent(&self.projects[p].repo);
            note_config_absent(form, &absent);
            #[cfg(target_os = "linux")]
            note_closed_clones(form, self.closed_clones(&self.projects[p].repo));
            // gh checks each account with GitHub to list them: only as focus comes to the row.
            if before != form.focus
                && form.fields.get(form.focus).is_some_and(|f| f.label == GH_ACCOUNT)
            {
                let host = self.gh_host(form, p);
                self.list_gh_accounts(&host);
                self.fill_gh_accounts(form, p);
            }
        }
        self.list_choices(form);
        let signs_in = self.sign_in(form).is_some();
        choice_rows(form, signs_in);
        self.list_folders(form);
    }

    /// The active project form, once keys go to it: lists what its account can see, if it can
    /// sign in already (a saved account's), and a new project's folders to pick from.
    pub(super) fn project_form_opened(&mut self) {
        let form = match &mut self.mode {
            Mode::Settings(s) => &mut s.form,
            Mode::Form(f) => f,
            _ => return,
        };
        if !matches!(form.kind, FormKind::Project | FormKind::ProjectSettings(_)) {
            return;
        }
        let mut f = std::mem::replace(form, Box::new(Form::new(FormKind::Ticket, "", vec![])));
        self.list_choices(&mut f);
        let signs_in = self.sign_in(&f).is_some();
        choice_rows(&mut f, signs_in);
        self.list_folders(&mut f);
        match &mut self.mode {
            Mode::Settings(s) => s.form = f,
            Mode::Form(x) => *x = f,
            _ => {}
        }
    }

    /// Fills in the Ticket prefix of a tracker that has nothing to list it from, while it's empty
    /// or still the last suggestion: the prefix a board's tickets use, or one from the GitHub
    /// repository's or the project's name.
    fn suggest_prefix(&self, form: &mut Form) {
        let Some(t) = tracker_from_form(form).filter(|t| !t.provider.lists_choices()) else {
            return;
        };
        let typed = form.value("Ticket prefix");
        if !typed.is_empty() && form.suggested.as_deref() != Some(typed.as_str()) {
            return;
        }
        let (repo, name) = self.form_folder(form);
        let prefix = (repo.as_deref().and_then(|r| t.suggested_prefix(r)))
            .unwrap_or_else(|| local::default_prefix(&name));
        form.set("Ticket prefix", prefix.clone());
        form.suggested = Some(prefix);
    }

    /// The form's sign-in, once it has one: a site, and a saved account or a new one's
    /// credentials. None for a tracker with nothing to list.
    fn sign_in(&self, form: &Form) -> Option<SignIn> {
        let t = tracker_from_form(form).filter(|t| t.provider.lists_choices())?;
        if t.site.is_empty() {
            return None;
        }
        let (provider, site) = (t.provider, t.site);
        if let Some(id) = form.field("Account")?.chosen_id() {
            let a = self.config.accounts.iter().find(|a| a.id == id)?;
            let (email, source) = (a.email.clone(), a.token.clone());
            return Some(SignIn { provider, site, email, source, pasted: None });
        }
        let email =
            if provider.signs_in_with_email() { form.value("Email") } else { String::new() };
        if provider.signs_in_with_email() && email.is_empty() {
            return None;
        }
        let (source, pasted) = if takes_pasted(form) {
            match form.value("Token") {
                t if t.is_empty() => (form.stored.clone()?, None),
                t => {
                    keychain::check_token(&t).ok()?;
                    (String::new(), Some(t))
                }
            }
        } else {
            let source = store::env_source_from_shell(&form.value("Read from"));
            (store::is_token_source(&source).then_some(source)?, None)
        };
        Some(SignIn { provider, site, email, source, pasted })
    }

    /// Lists what the form's account can see in the background, once it can sign in and focus is
    /// off the fields it's typed in; drops a list for another sign-in.
    fn list_choices(&mut self, form: &mut Form) {
        let wanted = self.sign_in(form);
        if form.choices.as_ref().is_some_and(|c| Some(&c.asked) != wanted.as_ref()) {
            let dropped = form.choices.take();
            let label = dropped.map(|c| c.asked.provider.prefix_field());
            if let Some(f) = form.fields.iter_mut().find(|f| Some(f.label) == label) {
                f.list = List::default();
            }
        }
        let Some(asked) = wanted else { return };
        if form.choices.is_some() || SIGN_IN_FIELDS.contains(&form.fields[form.focus].label) {
            return;
        }
        self.checks += 1;
        let id = self.checks;
        form.choices =
            Some(Box::new(Choices { asked: asked.clone(), id, got: None, shown: vec![] }));
        // A saved account's token the clients read already: no password manager asked again.
        let known =
            asked.pasted.clone().or_else(|| self.trackers.token(&asked.source).map(String::from));
        let k = self.keychain.clone().unwrap_or_else(Keychain::os);
        let what = "listing what the account can see".to_string();
        let work = move || {
            let SignIn { provider, site, email, source, .. } = asked;
            let a = Account {
                id: String::new(),
                provider,
                site: site.clone(),
                email,
                token: source,
                extra: Default::default(),
            };
            let token = match known {
                Some(token) => Ok(token),
                // The keychain the form saves to: a unit test's stub.
                None => match keychain::name_of(&a.token) {
                    Some(name) => k.read(name),
                    None => a.resolve_token(),
                },
            };
            let t = Tracker {
                provider,
                site,
                folder: None,
                key: String::new(),
                account: None,
                extra: Default::default(),
            };
            let got = token.and_then(|token| {
                Client::new(&t, Path::new(""), Some((&a, &token)))
                    .and_then(|c| c.choices())
                    .unwrap_or_else(|| Ok(Vec::new()))
            });
            Msg::Choices(id, got)
        };
        self.reporter().spawn(what, work, move |e| Msg::Choices(id, Err(e)));
    }

    /// What the form's account can see came in: the prefix field lists it, and the only one is
    /// picked when none is typed.
    pub(super) fn choices_listed(&mut self, id: u64, got: Result<Vec<Choice>, String>) {
        let form = match &mut self.mode {
            Mode::Settings(s) => &mut s.form,
            Mode::Form(f) => f,
            _ => return,
        };
        let Some(c) = form.choices.as_mut().filter(|c| c.id == id) else { return };
        let field = c.asked.provider.prefix_field();
        if let Ok([only]) = got.as_deref()
            && form.value(field).is_empty()
        {
            let key = only.key.clone();
            form.set(field, key);
        }
        if let Some(c) = form.choices.as_mut() {
            c.got = Some(got);
        }
        choice_rows(form, true);
    }

    /// The host project `p`'s gh account is one of gh's logins on, read once a form, when the
    /// row is first focused: git runs on the UI thread, so not on every move through Settings.
    fn gh_host(&self, form: &mut Form, p: usize) -> String {
        if let Some(h) = &form.gh_host {
            return h.clone();
        }
        let project = &self.projects[p];
        let host = gh_auth::host_of(project);
        form.gh_host = Some(host.clone());
        host
    }

    /// Why the folder `repo` has no PR panel: its readiness's, or, for a saved gh account that
    /// isn't a GitHub login (edited by hand), that.
    pub(super) fn no_pr_panel(&self, repo: &Path) -> String {
        let gh = self.gh(repo);
        if gh == github::Gh::NotAccount
            && let Some(login) = self.github_login(repo)
            && !gh_auth::is_login(&login)
        {
            return gh_auth::not_a_login(&login);
        }
        match gh.lost() {
            true => format!("{}, then {} r", gh.why(), crate::keys::prefix()),
            false => gh.why().to_string(),
        }
    }

    /// Asks gh which accounts it's logged into on `host`, in the background, unless it's listing
    /// them or did lately.
    fn list_gh_accounts(&mut self, host: &str) {
        let known = self.gh_accounts.entry(host.to_string()).or_default();
        if known.listing {
            return;
        }
        if let (Some(at), Some(got)) = (known.at, &known.got) {
            let kept = if got.is_ok() { GH_ACCOUNTS_KEPT } else { GH_ACCOUNTS_FAILED_KEPT };
            if at.elapsed() < kept {
                return;
            }
        }
        known.listing = true;
        let host = host.to_string();
        // Unit tests answer with `Msg::GhAccounts` themselves: gh is never run.
        if cfg!(test) {
            return;
        }
        let what = format!("listing gh's accounts on {host}");
        let failed = host.clone();
        let work = move || {
            let got = gh_auth::accounts(&host);
            Msg::GhAccounts(host, got)
        };
        self.reporter().spawn(what, work, move |e| Msg::GhAccounts(failed, Err(e)));
    }

    /// What gh listed for `host` came in: a project form open on that host shows it.
    pub(super) fn gh_accounts_listed(
        &mut self,
        host: &str,
        got: Result<Vec<gh_auth::Account>, String>,
    ) {
        let listed = GhAccounts { at: Some(Instant::now()), got: Some(got), listing: false };
        self.gh_accounts.insert(host.to_string(), listed);
        let Mode::Settings(s) = &mut self.mode else { return };
        let FormKind::ProjectSettings(p) = s.form.kind else { return };
        if s.form.gh_host.as_deref() != Some(host) {
            return;
        }
        let mut form =
            std::mem::replace(&mut s.form, Box::new(Form::new(FormKind::Ticket, "", vec![])));
        self.fill_gh_accounts(&mut form, p);
        if let Mode::Settings(s) = &mut self.mode {
            s.form = form;
        }
    }

    /// Fills project `p`'s GitHub account picker from what gh listed for its host, keeping what's
    /// picked: gh's active account, the accounts listed, and the one saved, when gh doesn't list
    /// it (still being listed, or not logged in any more).
    fn fill_gh_accounts(&self, form: &mut Form, p: usize) {
        let project = &self.projects[p];
        let Some(i) = form.fields.iter().position(|f| f.label == GH_ACCOUNT) else { return };
        let host = form.gh_host.clone();
        let f = &form.fields[i];
        let picked = match f.choices.is_empty() {
            true => project.github_account.clone(),
            false => f.chosen_id().filter(|l| !l.is_empty()).map(String::from),
        };
        let known = host.as_ref().and_then(|h| self.gh_accounts.get(h));
        let listed = known.and_then(|k| k.got.as_ref());
        let mut choices = vec![gh_auth::ACTIVE.to_string()];
        let mut ids = vec![String::new()];
        for a in listed.and_then(|l| l.as_ref().ok()).into_iter().flatten() {
            let active = if a.active { " · active in gh" } else { "" };
            choices.push(format!("{}{active}", a.login));
            ids.push(a.login.clone());
        }
        if let Some(l) = &picked
            && !ids.contains(l)
        {
            let gone = if matches!(listed, Some(Ok(_))) { " · not logged in" } else { "" };
            choices.push(format!("{}{gone}", untrusted::line(l)));
            ids.push(l.clone());
        }
        let at = picked.and_then(|l| ids.iter().position(|i| *i == l)).unwrap_or(0);
        let shown = host.as_deref().map(untrusted::line);
        let f = &mut form.fields[i];
        f.value = choices[at].clone();
        f.choices = choices;
        f.ids = ids;
        let listing = known.is_some_and(|k| k.listing);
        f.hint = match (listed, shown) {
            (_, None) => "the PR panel, GitHub Issues and the project's sessions use it; \
                 gh's accounts are listed here"
                .into(),
            (None | Some(Err(_)), Some(h)) if listing => format!("listing gh's accounts on {h}…"),
            (None, Some(h)) => format!(
                "the PR panel, GitHub Issues and the project's sessions use it; \
                 gh's accounts on {h} are listed here"
            ),
            (Some(Err(e)), _) => e.clone(),
            (Some(Ok(a)), Some(h)) if a.is_empty() => {
                format!("gh isn't logged in on {h}; run gh auth login --hostname {h}")
            }
            (Some(Ok(_)), _) => {
                "←/→ to pick; the PR panel, GitHub Issues and the project's sessions use it".into()
            }
        };
    }

    /// Fills the Account picker with the accounts for the chosen tracker, selecting the one
    /// `current` uses, else one that fits its site, else the one it would pick by default.
    pub(super) fn refresh_accounts(&self, form: &mut Form, current: Option<&Tracker>) {
        let Some(f) = form.fields.iter().position(|f| f.label == "Account") else { return };
        let Some(t) = tracker_from_form(form).filter(|t| t.provider.needs_account()) else {
            let f = &mut form.fields[f];
            f.choices = vec!["—".into()];
            f.ids = Vec::new();
            f.value = "—".into();
            f.hint = "no account needed".into();
            return;
        };
        let accounts: Vec<&store::Account> =
            self.config.accounts.iter().filter(|a| a.provider == t.provider).collect();
        let mut choices = store::account_labels(&accounts);
        choices.push(NEW_ACCOUNT.into());
        let ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
        // Keep what was picked when the tracker changes back and forth, unless another account
        // fits the site; a Linear key only fits its own workspace.
        let fits = accounts.iter().find(|a| a.matches(&t)).map(|a| a.id.clone());
        let keep = form.fields[f].chosen_id().map(str::to_string).filter(|id| {
            accounts.iter().any(|a| {
                &a.id == id
                    && (a.matches(&t) || (t.provider.account_spans_sites() && fits.is_none()))
            })
        });
        let picked = current
            .filter(|c| c.provider == t.provider)
            .and_then(|c| self.config.account_for(c))
            .map(|i| self.config.accounts[i].id.clone())
            .or(keep)
            .or(fits)
            .or_else(|| self.config.account_for(&t).map(|i| self.config.accounts[i].id.clone()));
        let value = picked
            .and_then(|id| ids.iter().position(|i| *i == id))
            .map_or_else(|| NEW_ACCOUNT.to_string(), |i| choices[i].clone());
        let f = &mut form.fields[f];
        f.choices = choices;
        f.ids = ids;
        f.value = value;
        f.cut_middle = true;
    }

    /// Whether `folder` can be a new project, called `name`, or after its folder when None: the
    /// project's folder (`Looked::repo`) and name.
    /// Runs git, and changes nothing.
    pub(super) fn check_new_project(
        &self,
        folder: &Path,
        name: Option<&str>,
    ) -> Result<NewProject, NotNew> {
        let at = look(folder).map_err(NotNew::Folder)?;
        new_project(&self.projects, &at, name)
    }

    /// Adds `new`, with no tracker and as `check_new_project` found it, and its first agent if one
    /// is given, whose session starts as any added does; `focus` as for `add_agent_as`. The agent's
    /// index in `tickets`. Err leaves neither: what could have changed since the check, and the
    /// agent's name, are looked at first. Asking for the session (`ask_for`) is the caller's.
    pub(super) fn add_new_project(
        &mut self,
        new: NewProject,
        agent: Option<FirstAgent>,
        focus: bool,
    ) -> Result<Option<usize>, String> {
        already_a_project(&self.projects, &new.repo).map_err(|e| e.to_string())?;
        if self.projects.iter().any(|p| p.name == new.name) {
            return Err(name_taken(&new.name).to_string());
        }
        if agent.as_ref().is_some_and(|a| store::slug(a.name).is_empty()) {
            return Err(super::tickets::NAMELESS.into());
        }
        let p = self.add_project(Project {
            name: new.name,
            repo: new.repo,
            tracker: None,
            collapsed: false,
            closed_agents: Vec::new(),
            closed_tickets: Vec::new(),
            worktrees: WorktreePrefs::default(),
            github_account: None,
            sandboxed: false,
            sandbox_readable: Vec::new(),
            sandbox_hosts: Vec::new(),
            sandbox_links: Vec::new(),
            message_board: false,
            extra: Default::default(),
        });
        let Some(a) = agent else { return Ok(None) };
        // Normal: agents work in the main checkout, where a sandboxed session never runs.
        let (Added::New(i) | Added::Open(i)) =
            self.add_agent_as(p, a.name, a.cli, a.role, focus, false, None)?;
        Ok(Some(i))
    }

    /// Adds a project (`existing` None) or saves the settings of project `existing`. A new account
    /// filled in on the form is checked and saved with it.
    pub(super) fn submit_project(
        &mut self,
        form: &mut Form,
        existing: Option<usize>,
    ) -> Result<(), String> {
        let (repo, name) = match existing {
            Some(p) => {
                let name = form.value("Name");
                if name.is_empty() {
                    return Err("Enter a name".into());
                }
                if self.projects.iter().enumerate().any(|(i, x)| i != p && x.name == name) {
                    return Err(name_taken(&name).to_string());
                }
                (self.projects[p].repo.clone(), name)
            }
            None => {
                let input = form.value("Path");
                if input.is_empty() {
                    return Err("Enter the folder's path".into());
                }
                let path = expand_tilde(&input);
                let new = self.check_new_project(&path, None).map_err(|e| e.to_string())?;
                (new.repo, new.name)
            }
        };

        let worktrees = match existing {
            Some(p) => WorktreePrefs {
                extra: self.projects[p].worktrees.extra.clone(),
                ..worktree_prefs_from_form(form)?
            },
            None => WorktreePrefs::default(),
        };

        if let Some(p) = tracker_from_form(form).map(|t| t.provider)
            && let Some(i) = form.fields.iter().position(|f| f.label == p.prefix_field())
        {
            take_pick(form, i, false);
        }
        let mut tracker = tracker_from_form(form);
        // What a newer taskman saved about the tracker stays while it's the same kind.
        if let Some(t) = &mut tracker
            && let Some(old) = existing.and_then(|p| self.projects[p].tracker.as_ref())
            && old.provider == t.provider
        {
            t.extra = old.extra.clone();
        }
        if let Some(t) = &mut tracker
            && t.provider.has_board()
        {
            if t.folder.as_ref().is_none_or(String::is_empty) {
                t.folder = Some(local::FOLDER.into());
            }
            if t.key.is_empty() {
                return Err(
                    "Enter a ticket prefix: new tickets are numbered after it, like WP-3".into()
                );
            }
        }
        if let Some(t) = &mut tracker
            && t.provider.site_from_remote()
        {
            t.site = github_site(&repo)?;
            if t.key.is_empty() {
                t.key = local::default_prefix(t.site.rsplit('/').next().unwrap_or_default());
            }
        }
        // What the new account's connection test found, for the toast.
        let mut connected = None;
        if let Some(t) = &mut tracker {
            if t.site.is_empty() && !t.provider.has_board() {
                return Err(t.provider.site_missing().into());
            }
            if !t.key.is_empty() && !ticket_key::is_prefix(&t.key) {
                return Err(format!(
                    "{} isn't a ticket prefix: letters and digits, starting with a letter (like ENG)",
                    t.key
                ));
            }
            if t.provider.needs_account() {
                let picked =
                    form.fields.iter().find(|f| f.label == "Account").and_then(Field::chosen_id);
                let saved = self
                    .config
                    .accounts
                    .iter()
                    .position(|a| a.provider == t.provider && Some(a.id.as_str()) == picked);
                match saved {
                    Some(i) => {
                        t.account = Some(self.config.accounts[i].id.clone());
                        if !self.prefix_found(form, t, i)? {
                            return Ok(());
                        }
                    }
                    None => match self.new_account(form, t)? {
                        Some(toast) => connected = Some(toast),
                        None => return Ok(()),
                    },
                }
            }
        }

        let sandbox = match existing {
            Some(p) => self.sandbox_from_form(form, p, tracker.is_some())?,
            None => Sandbox::default(),
        };
        let collapsed = existing.is_some_and(|p| self.projects[p].collapsed);
        let github_account = form
            .field(GH_ACCOUNT)
            .and_then(Field::chosen_id)
            .filter(|l| !l.is_empty())
            .map(String::from);
        let closed_agents =
            existing.map(|p| self.projects[p].closed_agents.clone()).unwrap_or_default();
        let closed_tickets =
            existing.map(|p| self.projects[p].closed_tickets.clone()).unwrap_or_default();
        let project = Project {
            name,
            repo,
            tracker: tracker.clone(),
            collapsed,
            closed_agents,
            closed_tickets,
            worktrees,
            github_account,
            sandboxed: sandbox.on,
            sandbox_readable: sandbox.readable,
            sandbox_hosts: sandbox.hosts,
            // Kept as recorded: the offer, once the project's saved, records them anew.
            sandbox_links: existing
                .map(|p| self.projects[p].sandbox_links.clone())
                .unwrap_or_default(),
            message_board: form.value(BOARD) == BOARD_ON,
            extra: existing.map(|p| self.projects[p].extra.clone()).unwrap_or_default(),
        };
        if let Some(board) = tracker.as_ref().and_then(|t| t.board(&project.repo)) {
            local::ensure_columns(&board)
                .map_err(|e| format!("Couldn't create {}: {e}", store::tilde(&board)))?;
        }
        let name = project.name.clone();
        #[cfg(target_os = "linux")]
        let turned_on = existing.is_some_and(|p| project.sandboxed && !self.projects[p].sandboxed);
        if let Some(p) = existing {
            self.save_sandbox_first(p, &project)?;
        }
        #[cfg(target_os = "linux")]
        let repo = project.repo.clone();
        match existing {
            Some(p) => {
                let old = self.projects[p].name.clone();
                self.update_project(p, project);
                self.rename_asking_project(&old, &name);
            }
            None => {
                let p = self.add_project(project);
                self.open_ticket_form(Some(p));
            }
        }
        // A preflight under way judged the settings as they were.
        #[cfg(target_os = "linux")]
        self.drop_preflights(&repo);
        if let Some(toast) = connected {
            let done = if existing.is_some() { "Saved" } else { "Added project" };
            self.toast(format!("{done} {name} · {toast}"));
        }
        // Each time it's turned on, and only then: what Claude Code's folder lacks, and its links.
        #[cfg(target_os = "linux")]
        if turned_on {
            self.offer_config(&repo);
        }
        Ok(())
    }

    /// Whether the prefix of `t`, whose account is the saved one at `i`, is one it can see: in the
    /// list when there is one, else checked with Jira in the background (Ok(false) while that
    /// runs). Err once, when it isn't; Enter again saves anyway.
    fn prefix_found(&mut self, form: &mut Form, t: &Tracker, i: usize) -> Result<bool, String> {
        if form.save_anyway || t.key.is_empty() {
            return Ok(true);
        }
        if let Some(e) = unlisted(form, t) {
            form.save_anyway = true;
            return Err(e);
        }
        // An account that sees no project can still use one: Jira says whether it's there.
        if listed(form).is_some_and(|l| !l.is_empty()) || !t.provider.checks_prefix() {
            return Ok(true);
        }
        let a = &self.config.accounts[i];
        let Some(client) = self
            .trackers
            .token(&a.token)
            .and_then(|token| Client::new(t, Path::new(""), Some((a, token))))
        else {
            return Ok(true);
        };
        match form.checked.clone() {
            Some(Check::Project(Ok(false))) => {
                form.save_anyway = true;
                Err(no_project(t))
            }
            Some(Check::Project(_)) => Ok(true),
            _ => {
                let key = t.key.clone();
                self.start_check(form, move |_| Check::Project(client.project_exists(&key)));
                Ok(false)
            }
        }
    }

    /// The account filled in on the form for `t`: put in the keychain if a token was pasted,
    /// tested, and saved, with `t` set to use it; returns the toast saying it connected. Ok(None)
    /// while the check runs in the background; Err when it failed, after which Enter again saves
    /// anyway.
    fn new_account(&mut self, form: &mut Form, t: &mut Tracker) -> Result<Option<String>, String> {
        let site = form.value(t.provider.site_field().unwrap_or("Site"));
        let (account, write) = self.draft_account(form, t.provider, site, None)?;
        let (verdict, project) = match form.checked.clone() {
            Some(Check::Stored(Err(e))) => {
                form.checked = None;
                return Err(stored_error(&e));
            }
            Some(Check::Account(v)) => (v, None),
            Some(Check::Signed(v, p)) => (v, Some(p)),
            _ => {
                // A Jira prefix typed with no list to go by is checked with the connection.
                let unlisted = listed(form).is_none_or(<[Choice]>::is_empty);
                let project = (t.provider.checks_prefix() && !t.key.is_empty() && unlisted)
                    .then(|| t.key.clone());
                self.check_account(form, &account, Some(t.site.clone()), true, write, project);
                return Ok(None);
            }
        };
        self.stored(form, &account, write.is_some());
        let toast = self.account_verdict(form, &account, Some(&t.site), verdict)?;
        if !form.save_anyway {
            if let Some(Ok(false)) = project {
                form.save_anyway = true;
                return Err(no_project(t));
            }
            if let Some(e) = unlisted(form, t) {
                form.save_anyway = true;
                return Err(e);
            }
        }
        let i = self.keep_account(account, None);
        t.account = Some(self.config.accounts[i].id.clone());
        Ok(Some(toast))
    }

    /// The Sessions section of project `p`'s settings (`tracker`: whether the form has one). Kept
    /// as saved while its rows are hidden. Sandbox is the default for new sessions only, so it
    /// changes no session; turning it on is refused for clones that would be kept where they're
    /// refused: inside the checkout, or on a Windows drive.
    fn sandbox_from_form(&self, form: &Form, p: usize, tracker: bool) -> Result<Sandbox, String> {
        let proj = &self.projects[p];
        let kept = Sandbox {
            on: proj.sandboxed,
            readable: proj.sandbox_readable.clone(),
            hosts: proj.sandbox_hosts.clone(),
        };
        // A project with no tracker has agents only, which never start sandboxed: the default
        // would say otherwise, with no row to turn it off.
        if !tracker && proj.sandboxed {
            return Err("Tracker: turn Sandbox off and save first, then remove the tracker".into());
        }
        if form.field("Sandbox").is_none_or(|f| f.hidden) || !tracker {
            return Ok(kept);
        }
        if form.value("Sandbox") != SANDBOX_ON {
            return self.sandbox_off(form, p, kept);
        }
        self.sandbox_on(form, p)
    }

    /// The Sessions section of project `p`'s settings with Sandbox off: what its sandboxed
    /// sessions may also reach, checked when it isn't as saved (`kept`).
    #[cfg(target_os = "linux")]
    fn sandbox_off(&self, form: &Form, p: usize, kept: Sandbox) -> Result<Sandbox, String> {
        if form.field(ALSO_READABLE).is_none_or(|f| f.hidden) {
            return Ok(Sandbox { on: false, ..kept });
        }
        let typed = |label| crate::sandbox::entries(&form.value(label));
        let readable = match typed(ALSO_READABLE) == kept.readable {
            true => kept.readable,
            false => self.readable_from_form(form, &self.projects[p].repo)?,
        };
        let hosts = match typed(ALSO_REACHABLE) == kept.hosts {
            true => kept.hosts,
            false => hosts_from_form(form)?,
        };
        Ok(Sandbox { on: false, readable, hosts })
    }

    /// The rows are shown on Linux only: kept as saved.
    #[cfg(not(target_os = "linux"))]
    fn sandbox_off(&self, _: &Form, _: usize, kept: Sandbox) -> Result<Sandbox, String> {
        Ok(Sandbox { on: false, ..kept })
    }

    /// The Sessions section of project `p`'s settings with Sandbox on, checked.
    #[cfg(target_os = "linux")]
    fn sandbox_on(&self, form: &Form, p: usize) -> Result<Sandbox, String> {
        let proj = &self.projects[p];
        if form.value("Folder") == INSIDE {
            return Err("Folder: a sandboxed project's clones go beside the repo, never inside \
                        its checkout; choose Beside the repo"
                .into());
        }
        let readable = self.readable_from_form(form, &proj.repo)?;
        let hosts = hosts_from_form(form)?;
        if !proj.sandboxed {
            self.sandbox_refusal(p)?;
        }
        Ok(Sandbox { on: true, readable, hosts })
    }

    /// Never on: the row is shown on Linux only.
    #[cfg(not(target_os = "linux"))]
    fn sandbox_on(&self, _: &Form, _: usize) -> Result<Sandbox, String> {
        Err("sandboxed sessions are Linux only for now: turn Sandbox off for this project".into())
    }

    /// The "Also readable" folders as typed, each checked (`sandbox::readable`).
    #[cfg(target_os = "linux")]
    fn readable_from_form(&self, form: &Form, repo: &Path) -> Result<Vec<String>, String> {
        let home = store::home();
        let typed = crate::sandbox::entries(&form.value(ALSO_READABLE));
        for t in &typed {
            crate::sandbox::readable(t, &home, repo)
                .map_err(|e| format!("{ALSO_READABLE}: {e}"))?;
        }
        Ok(typed)
    }

    /// Why project `p`'s sessions can't be sandboxed by default, if so: clones can't be kept
    /// where it is. Changing the default changes no session (`Ticket::sandboxed`), so the
    /// project's sessions may be running.
    #[cfg(target_os = "linux")]
    pub(in crate::app) fn sandbox_refusal(&self, p: usize) -> Result<(), String> {
        let repo = &self.projects[p].repo;
        let drives = crate::sandbox::drives().map_err(|e| format!("Sandbox: {e}"))?;
        if drives.iter().any(|d| repo.starts_with(d)) {
            return Err("Sandbox: the project is on a Windows drive, where clones can't be kept; \
                        move it into WSL's own disk (under ~) to sandbox it"
                .into());
        }
        Ok(())
    }

    /// Saves project `p` changed to `project` before anything goes by it, when its sandbox
    /// changes: a sandboxed session starts by the saved state (`taskman resume`, the hooks), so
    /// the TUI's own view never runs ahead of it. Err, with nothing changed, when it can't be.
    fn save_sandbox_first(&mut self, p: usize, project: &Project) -> Result<(), String> {
        let old = &self.projects[p];
        if (old.sandboxed, &old.sandbox_readable, &old.sandbox_hosts)
            == (project.sandboxed, &project.sandbox_readable, &project.sandbox_hosts)
        {
            return Ok(());
        }
        let old = std::mem::replace(&mut self.projects[p], project.clone());
        let saved = self.try_save();
        self.projects[p] = old;
        saved.map_err(|e| format!("Not saved: {e}"))
    }

    /// Adds `project`, checked; its index.
    fn add_project(&mut self, project: Project) -> usize {
        self.check_github(vec![project.repo.clone()]);
        self.projects.push(project);
        self.save();
        self.rebuild_clients();
        let p = self.projects.len() - 1;
        self.toast(format!("Added project {}", self.projects[p].name));
        p
    }

    pub(super) fn update_project(&mut self, p: usize, project: Project) {
        let tracker_changed = self.projects[p].tracker != project.tracker;
        let account_changed = self.projects[p].github_account != project.github_account;
        if tracker_changed {
            self.open_issues.remove(&project.repo);
        }
        self.projects[p] = project;
        self.save();
        self.rebuild_clients();
        // Refetch the tracker panel of this project's tickets; drop what the old tracker showed.
        for tv in &mut self.tickets {
            if tv.t.repo == self.projects[p].repo {
                if tracker_changed {
                    tv.jira = Remote::new();
                }
                tv.jira.request(true);
                if account_changed {
                    tv.pr.request(true);
                }
            }
        }
        if account_changed {
            // Whether gh can show PRs as the new account.
            self.check_github(vec![self.projects[p].repo.clone()]);
        }
        self.toast(format!("Saved {}", self.projects[p].name));
        self.settings_show(SettingsItem::Project(p), self.project_settings_form(p), false);
    }

    /// Removes a project and its tickets (their Claude sessions stop; worktrees and branches stay).
    /// Saved before the sessions stop and their claims go: while the state lists them, `taskman
    /// resume` finds them. Nothing changes when it can't be saved, and the toast says so.
    pub(super) fn delete_project(&mut self, p: usize) {
        let repo = self.projects[p].repo.clone();
        let name = untrusted::line(&self.projects[p].name);
        // Its closed tickets' clones are let go with it, their folders kept: those Kept, and those
        // whose close keeps failing (its repository gone, say), which may never finish. A close
        // still trying waits, as does a clone whose ticket is open: its close keeps its work.
        let ours = |r: &&clone::Record| r.owner.repo == repo;
        #[cfg(target_os = "linux")]
        let let_go = |r: &clone::Record| self.let_go_with_project(r);
        #[cfg(not(target_os = "linux"))]
        let let_go = |r: &clone::Record| r.stage == clone::Stage::Kept;
        if let Some(r) =
            self.clones.iter().filter(ours).find(|r| r.stage == clone::Stage::Closing && !let_go(r))
        {
            return self.error(format!(
                "Kept project {name}: {}'s clone is still closing; once it's kept, delete it",
                r.owner.key
            ));
        }
        let open = self.clones.iter().filter(ours).filter(|r| !let_go(r)).count();
        if open > 0 {
            return self.error(format!(
                "Kept project {name}: it has {open} sandboxed clone{}; close its tickets first, \
                 and once they're kept, delete it",
                if open == 1 { "" } else { "s" }
            ));
        }
        let clones = self.clones.clone();
        let forgotten: Vec<clone::Record> =
            self.clones.extract_if(.., |r| r.owner.repo == repo).collect();
        let sel = self.sel;
        // In Tiles, deleting the project shown, a session of it or its cards, goes out to every
        // project rather than into another's.
        let shown_gone =
            self.tickets.get(sel).is_some_and(|tv| tv.t.repo == repo && self.shown(sel))
                || (self.zoom() == Some(super::tiles::Zoom::Project)
                    && self.tile_project() == Some(p));
        let selected = self.tickets.get(self.sel).map(|tv| (tv.t.repo.clone(), tv.t.key.clone()));
        // Numbered, so a failed save can put them back in order.
        let (gone, kept): (Vec<_>, Vec<_>) =
            self.tickets.drain(..).enumerate().partition(|(_, tv)| tv.t.repo == repo);
        let places: Vec<usize> = kept.iter().map(|(n, _)| *n).collect();
        self.tickets = kept.into_iter().map(|(_, tv)| tv).collect();
        self.sel = selected
            .and_then(|(r, k)| self.tickets.iter().position(|tv| tv.t.is(&r, &k)))
            .unwrap_or(0)
            .min(self.tickets.len().saturating_sub(1));
        let project = self.projects.remove(p);
        if let Err(e) = self.try_save() {
            self.clones = clones;
            self.projects.insert(p, project);
            let mut all: Vec<_> =
                places.into_iter().zip(self.tickets.drain(..)).chain(gone).collect();
            all.sort_by_key(|(n, _)| *n);
            self.tickets = all.into_iter().map(|(_, tv)| tv).collect();
            self.sel = sel;
            return self.error(format!("Kept project {}: {e}", self.projects[p].name));
        }
        // A list still loading for it is dropped when it lands (`Listing`).
        self.open_issues.remove(&repo);
        self.commons.remove(&repo);
        for (_, mut tv) in gone {
            tv.stop_session();
            tv.hold = None;
            self.remove_files(&tv.t);
            // Its CLI may still be stopping: a quit waits for it.
            self.keep_reaper((tv.t.repo.clone(), tv.t.key.clone()), tv.take_reaper());
        }
        if shown_gone && self.tiled() {
            self.deleted_shown();
        }
        if self.mark_selected() {
            self.save();
        }
        self.rebuild_clients();
        // Said once their folders are closed off, with what of them wasn't fetched.
        #[cfg(target_os = "linux")]
        if !forgotten.is_empty() {
            return self.let_go(untrusted::line(&project.name), forgotten);
        }
        #[cfg(not(target_os = "linux"))]
        drop(forgotten);
        self.toast(format!("Deleted project {}", project.name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Off Linux, Sandbox can't be turned on: Settings says why.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn sandbox_is_refused_off_linux() {
        let app = super::super::test_support::offline(store::Saved::default());
        let form = Form::new(FormKind::ProjectSettings(0), "Project", Vec::new());
        let Err(said) = app.sandbox_on(&form, 0) else { panic!("turned on") };
        assert_eq!(
            said,
            "sandboxed sessions are Linux only for now: turn Sandbox off for this project"
        );
    }

    #[test]
    fn shows_tracker_account_and_worktree_rows_only_when_they_apply() {
        let app = super::super::test_support::offline(store::Saved::default());
        let mut fields = super::tracker_fields(&app);
        fields.push(Field::text("Branch", "{tracker}", ""));
        let mut form = Form::new(FormKind::ProjectSettings(0), "Project", fields);
        let shown =
            |f: &Form| f.fields.iter().filter(|x| !x.hidden).map(|x| x.label).collect::<Vec<_>>();
        let rows = |form: &mut Form, git, keychain: Option<&Keychain>| {
            super::show_project_rows(form, git, &app.config, keychain, false);
            shown(form)
        };
        assert_eq!(rows(&mut form, true, None), ["Tracker"]);
        // Linear, with no saved account: its workspace, a new account's fields and the team; with
        // no keychain, the token goes in a file.
        form.set("Tracker", "Linear");
        assert_eq!(form.value("Keep in"), "File");
        assert_eq!(
            rows(&mut form, true, None),
            ["Tracker", "Workspace", "Account", "Keep in", "Token", "Team", "Branch"]
        );
        form.set("Keep in", "Variable or command");
        assert_eq!(
            rows(&mut form, true, None),
            ["Tracker", "Workspace", "Account", "Keep in", "Read from", "Team", "Branch"]
        );
        // Jira asks for an email too; with a keychain, the token goes there.
        form.set("Tracker", "Jira");
        let keychain = Keychain::os();
        form.set("Keep in", "Keychain");
        assert_eq!(
            rows(&mut form, true, Some(&keychain)),
            ["Tracker", "Site", "Account", "Email", "Keep in", "Token", "Project", "Branch"]
        );
        // A saved account has no fields of its own here.
        let account = form.field_mut("Account").unwrap();
        (account.choices, account.ids) = (vec!["you@example.com".into()], vec!["jira-1".into()]);
        account.value = "you@example.com".into();
        assert_eq!(
            rows(&mut form, true, None),
            ["Tracker", "Site", "Account", "Project", "Branch"]
        );
        // No worktrees outside git; hidden rows are skipped by Tab but keep their values.
        assert_eq!(rows(&mut form, false, None), ["Tracker", "Site", "Account", "Project"]);
        form.focus_on("Project");
        assert_eq!(form.next_focus(1), 0);
        assert_eq!(form.value("Branch"), "{tracker}");
        // Local files: a folder instead of a site, a prefix typed, and no account.
        form.set("Tracker", "Local files");
        assert_eq!(
            rows(&mut form, true, None),
            ["Tracker", "Tickets folder", "Ticket prefix", "Branch"]
        );
        let t = super::tracker_from_form(&form).unwrap();
        assert_eq!((t.provider, t.folder.as_deref()), (Provider::Local, Some("workplan")));
    }

    #[test]
    fn picks_the_choice_highlighted_typed_or_the_only_one_matching() {
        let mut form = Form::new(FormKind::Project, "", vec![Field::text("Project", "", "")]);
        let choice = |key: &str, name: &str| Choice { key: key.into(), name: name.into() };
        let asked = SignIn {
            provider: Provider::Jira,
            site: "https://example.atlassian.net".into(),
            email: "you@example.com".into(),
            source: "env:JIRA_API_TOKEN".into(),
            pasted: None,
        };
        let all = vec![
            choice("ENG", "Engineering"),
            choice("OPS", "Operations"),
            choice("WEB", "Website"),
        ];
        form.choices =
            Some(Box::new(Choices { asked, id: 1, got: Some(Ok(all)), shown: Vec::new() }));
        let pick = |form: &mut Form, typed: &str, at: Option<usize>| {
            form.fields[0].value = typed.into();
            form.fields[0].list.at = at;
            // The list as the field shows it, then what it picks.
            form.choices.as_mut().unwrap().shown = tracker::choosing(listed(form).unwrap(), typed)
                .iter()
                .map(|c| c.key.clone())
                .collect();
            take_pick(form, 0, false);
            form.fields[0].value.clone()
        };
        assert_eq!(pick(&mut form, "", Some(2)), "WEB");
        assert_eq!(pick(&mut form, "o", Some(0)), "OPS");
        assert_eq!(pick(&mut form, "opera", None), "OPS");
        // A key typed stays as typed, listed or not; several matches pick none.
        assert_eq!(pick(&mut form, "eng", None), "eng");
        assert_eq!(pick(&mut form, "QA", None), "QA");
        assert_eq!(pick(&mut form, "e", None), "e");
        let t = |key: &str| Tracker {
            provider: Provider::Jira,
            site: "https://example.atlassian.net".into(),
            folder: None,
            key: key.into(),
            account: None,
            extra: Default::default(),
        };
        assert_eq!(unlisted(&form, &t("ENG")), None);
        assert_eq!(unlisted(&form, &t("")), None);
        assert_eq!(
            unlisted(&form, &t("QA")).as_deref(),
            Some(
                "QA isn't one of the 3 projects this account can see. Pick one from the list, or press Enter again to save anyway."
            )
        );
    }

    #[test]
    fn keeps_only_worktree_settings_that_differ() {
        let form = |create: &str, branch: &str, folder: &str| {
            let fields = vec![
                Field::text("New tickets", create, ""),
                Field::text("Branch", branch, ""),
                Field::text("Folder", folder, ""),
            ];
            Form::new(FormKind::Project, "", fields)
        };
        let prefs =
            |create, branch, folder| worktree_prefs_from_form(&form(create, branch, folder));
        // "Create one" is the default everywhere, so it isn't saved; "Don't create" is.
        assert_eq!(
            prefs("Create one", "{tracker}", "Beside the repo"),
            Ok(WorktreePrefs::default())
        );
        assert!(WorktreePrefs::default().creates());
        let off = prefs("Don't create", "{tracker}", "Beside the repo").unwrap();
        assert_eq!(off.create, Some(false));
        assert!(!off.creates());
        let custom = prefs("Don't create", "feature/{KEY}-{slug}", "Inside, like Claude").unwrap();
        assert_eq!((custom.branch.as_deref(), custom.inside), (Some("feature/{KEY}-{slug}"), true));
        assert!(prefs("Create one", "feature/{slug}", "Beside the repo").is_err());
    }
}
