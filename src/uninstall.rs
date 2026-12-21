//! `taskman uninstall`: removes taskman in one step, as `rustup self uninstall` does. By default
//! only the program goes, when it's a copy the install script or `taskman update` put there, and
//! the user's data stays for a reinstall to pick up, as `apt remove` leaves it; `--purge` (or yes
//! to the second question) removes that too, as `apt purge` does: the config and state folders and
//! the tokens taskman saved, in the keychain or its own token folder. Data and tokens go together,
//! so no account is left pointing at a token that's gone. It lists what it will remove and asks
//! first. The background service (`taskman service install`) goes with the program, stopped
//! first, so no unit is left starting a program that's gone. Repositories, worktrees, branches,
//! shell files and the CLIs' own folders are the user's and stay; it lists the worktrees taskman
//! made that are still there. The guide's "Uninstall" section lists the same things, for removing
//! taskman by hand.

use crate::cli::{Arg, Lexer, out};
use crate::keychain::{self, Keychain};
use crate::remote::{Found, PurgeItem};
use crate::status::real;
use crate::store::{self, Config, Saved};
use crate::update::{self, Installs};
use crate::{add, keys, resume, service, token_file};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

const USAGE: &str = "Usage: taskman uninstall [--yes] [--purge]

Removes this program, with the background service if you set one up (taskman service install),
and asks whether to remove your data too: your projects, accounts and settings, saved state, and
the tokens taskman saved in your keychain or in its token folder. Kept, a reinstall picks them up
again. Lists what it will remove and asks first. Your repositories, worktrees and branches stay,
and so do Claude Code's and Codex's own folders. A copy installed with cargo or Homebrew, or built
from source, stays too: remove it the way it was installed.

  --purge  remove your data and tokens too
  --yes    don't ask, as where there's no terminal to ask in: the program and the service only,
           or with --purge your data and tokens too";

/// The data's question: the second, after the program's, or the only one when the program stays.
const PURGE: &str = "Also remove your projects, accounts, saved state and tokens? They'd be used again if you reinstall.";
const PURGE_ONLY: &str = "Remove your projects, accounts, saved state and tokens? They'd be used again if you reinstall.";

pub fn run(args: &[String]) -> i32 {
    crate::cli::run("uninstall", USAGE, args, |args| uninstall(parse_args(args)?))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Args {
    yes: bool,
    purge: bool,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut lex = Lexer::new(args, USAGE);
    while let Some(arg) = lex.next()? {
        match arg {
            Arg::Option("--yes" | "-y") => out.yes = true,
            Arg::Option("--purge") => out.purge = true,
            Arg::Option(_) => return Err(lex.unknown()),
            Arg::Word(w) => return Err(format!("unknown argument {w}\n\n{USAGE}")),
        }
    }
    Ok(out)
}

fn uninstall(args: Args) -> Result<i32, String> {
    let service = service::installed()?;
    // Only where there's a service to stop: a tmux of the user's own on the same socket name, or a
    // unit of theirs named taskman.service, isn't one.
    if service.is_some() {
        service::not_inside("taskman uninstall")?;
    }
    // The background service's taskman is stopped with the service, below; one on another machine
    // sharing the state folder can't be.
    let services = service.is_some()
        && service::service_taskman_holds_the_state()
        && !add::running_elsewhere();
    // Its sessions would carry on, and its next save would write the state folder back.
    if add::tui_running() && !services {
        return Err(format!(
            "taskman is running: quit it ({} q, then Enter) so its sessions stop, then run taskman uninstall again",
            keys::prefix()
        ));
    }
    // Held until the state folder is gone, so no taskman starts meanwhile; the service's taskman
    // holds it until the service stops.
    let state = own(&store::state_dir());
    let mut lock = if state == Ok(true) && !services { Some(store::lock()?) } else { None };
    let plan = plan();
    if args.purge
        && let Some(e) = &plan.refused
    {
        return Err(e.clone());
    }
    let keychain = Keychain::os();
    print(&plan, &keychain, args.purge, service.as_ref());
    // The service goes with the program, or alone when the program stays.
    let program = plan.program.is_some() || service.is_some();
    let data = plan.has_data();
    let what = match (&plan.program, &service) {
        (Some(_), Some(_)) => "taskman (the program and its background service)",
        (None, Some(_)) => "taskman's background service",
        _ => "taskman (the program)",
    };
    if !program && !data {
        out!("\nNothing of taskman's is left to remove.");
        return Ok(0);
    }
    let purge = if args.yes {
        args.purge && data
    } else {
        if !std::io::stdin().is_terminal() {
            return Err(
                "there's no terminal to ask in: pass --yes to remove the program, or --yes --purge to remove your data and tokens too"
                    .into(),
            );
        }
        let first = match (program, args.purge && data) {
            (true, false) => Some(format!("Remove {what}?")),
            (true, true) if service.is_none() => {
                Some("Remove taskman, with your projects, accounts, saved state and tokens?".into())
            }
            (true, true) => Some(format!(
                "Remove {what}, with your projects, accounts, saved state and tokens?"
            )),
            // The program stays, so only the data's question is left.
            (false, _) => None,
        };
        if let Some(question) = &first
            && !confirm(question)?
        {
            out!("Nothing was removed.");
            return Ok(1);
        }
        match first {
            // The first question named the data too.
            Some(_) if args.purge => data,
            Some(_) => data && confirm(PURGE)?,
            None => confirm(PURGE_ONLY)?,
        }
    };
    if !program && !purge {
        out!("Nothing was removed.");
        return Ok(if args.yes { 0 } else { 1 });
    }
    // First, so its taskman saves and quits before anything of its goes.
    if let Some(service) = &service {
        out!("");
        service.remove()?;
        if lock.is_none() && state == Ok(true) {
            let held = |e: String| {
                if !store::locked() {
                    return e;
                }
                let who = service::lock_holder().map(|p| format!(" (pid {p})")).unwrap_or_default();
                format!(
                    "the service stopped, but a taskman{who} still holds {}: quit it, then run \
                     taskman uninstall again",
                    tilde(&store::state_dir())
                )
            };
            lock = Some(store::lock().map_err(held)?);
        }
    }
    let _lock = lock;
    if plan.program.is_none() && !purge {
        // Only the service went, which said so.
        return Ok(0);
    }
    Ok(if remove(&plan, &keychain, purge) { 0 } else { 1 })
}

/// What `taskman uninstall` removes, and what it leaves.
#[derive(Debug, Default)]
struct Plan {
    /// taskman's own files and folders, each with what it holds, removed whole. A link inside one
    /// is removed, never followed.
    paths: Vec<(PathBuf, &'static str)>,
    /// Keychain items, by name.
    items: Vec<String>,
    /// `taskman remote`'s keychain item, when its folder doesn't say whether the login keeps its
    /// tokens there: deleted if it's there, looked for only once a purge is decided. With whether
    /// the folder couldn't be read (`PurgeItem::LookFor`).
    look_for: Option<(String, bool)>,
    /// The token folder beside a `TASKMAN_CONFIG` file, which may hold other files: removed once
    /// its token files are, if nothing else is left in it.
    tokens_dir: Option<PathBuf>,
    /// `taskman remote`'s folder beside a `TASKMAN_CONFIG` file, likewise.
    remote_dir: Option<PathBuf>,
    /// The user's own files there by names `taskman remote` uses, when nothing shows it has been
    /// there (`remote::anothers_files`): then nothing in the folder is touched, and `look_for`'s
    /// item is mentioned only if it's found.
    theirs: Vec<PathBuf>,
    /// The running program, removed last.
    program: Option<PathBuf>,
    /// Why the program stays, when it does.
    program_stays: Option<String>,
    /// Worktrees taskman made that are still there: (repository, worktree).
    worktrees: Vec<(PathBuf, PathBuf)>,
    /// Why tickets.json couldn't be read, which leaves the worktrees unlisted.
    unread: Option<String>,
    /// Why the data can't be removed, if it can't: then the plan holds none, and it all stays.
    refused: Option<String>,
}

impl Plan {
    /// Whether there's data of the user's: what `--purge` removes.
    fn has_data(&self) -> bool {
        !self.paths.is_empty() || !self.items.is_empty() || self.may_be_in_keychain().is_some()
    }

    /// `look_for`'s item, when something shows that `taskman remote` was used.
    fn may_be_in_keychain(&self) -> Option<&(String, bool)> {
        self.look_for.as_ref().filter(|_| self.theirs.is_empty())
    }
}

/// Whether there's something at `path`, refusing a link: taskman removes only its own files and
/// folders, and reads none through a link either, so it never reaches what a link leads to. Only
/// `path` itself is taskman's: a link above it (macOS's /var, a home folder reached through one)
/// is where the user keeps it, and is used as it is. A relative path is refused too: what it
/// names depends on the folder taskman is run from, which may hold a folder of the user's
/// called taskman.
fn own(path: &Path) -> Result<bool, String> {
    if !path.is_absolute() {
        return Err(format!(
            "{} isn't a full path, so what it names depends on the folder you run taskman in. Set TASKMAN_CONFIG (or HOME) to a full path, then run taskman uninstall again.",
            path.display()
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            let to = std::fs::read_link(path)
                .map(|t| format!(" to {}", t.display()))
                .unwrap_or_default();
            Err(format!(
                "{} is a link{to}, and taskman removes only its own files and folders, not what a link leads to. Remove the link yourself (and what it leads to, if that's taskman's), then run taskman uninstall again.",
                tilde(path)
            ))
        }
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("couldn't look at {}: {e}", tilde(path))),
    }
}

fn plan() -> Plan {
    let mut plan = Plan::default();
    if let Err(e) = data(&mut plan) {
        plan = Plan { refused: Some(e), ..Plan::default() };
    }
    match program() {
        Some(Ok(exe)) => plan.program = Some(exe),
        Some(Err(why)) => plan.program_stays = Some(why),
        None => {}
    }
    plan
}

/// Adds the data and tokens to `plan`, and the worktrees it lists; refuses a link where one of
/// taskman's own paths should be, and a config.json it can't read, which would leave tokens behind.
fn data(plan: &mut Plan) -> Result<(), String> {
    let own_dir = store::own_config_dir();
    let config_dir = match &own_dir {
        Some(dir) => own(dir)?,
        None => false,
    };
    let config_path = store::config_path();
    let config: Config =
        if own(&config_path)? { store::read_json(&config_path)? } else { Config::default() };
    let tokens = token_file::dir();
    let tokens_there = own(&tokens)?;
    match own_dir {
        Some(dir) if config_dir => {
            let what = if tokens_there {
                "your accounts and settings, and the tokens saved in files"
            } else {
                "your accounts and settings"
            };
            plan.paths.push((dir, what));
        }
        Some(_) => {}
        // `TASKMAN_CONFIG` names a file in a folder that may hold other things: the file goes,
        // and in the token folder beside it, only the files its accounts read.
        None => {
            if config_path.exists() {
                plan.paths.push((config_path, "your accounts and settings"));
            }
            for a in &config.accounts {
                // In this token folder, however its path was spelled when the token was saved.
                if let Some(file) = token_file::file_of(&a.token)
                    && file.parent().is_some_and(|d| real(d) == real(&tokens))
                    && own(&file)?
                    && !plan.paths.iter().any(|(p, _)| *p == file)
                {
                    plan.paths.push((file, "a token saved in a file"));
                }
            }
            plan.tokens_dir = tokens_there.then_some(tokens);
        }
    }
    let state = store::state_dir();
    if own(&state)? {
        let saved =
            if own(&state.join("tickets.json"))? { store::load() } else { Ok(Saved::default()) };
        match saved {
            Ok(saved) => plan.worktrees = worktrees(&saved),
            Err(e) => plan.unread = Some(e),
        }
        plan.paths.push((state, "your projects, tickets and session state"));
    }
    // `taskman remote`'s folder, beside config.json. In the config folder, it goes with it; beside
    // a file of the user's (`TASKMAN_CONFIG`), only its own files go, then the folder if that
    // leaves it empty, as for the tokens; through a link, nothing, nor where files by its names
    // are the user's. Its keychain item, this profile's only, goes when its note names it, and is
    // looked for when the folder can't say (`remove`).
    let (remote, remote_item) = crate::remote::data().map_err(|f| f.message)?;
    let linked = std::fs::symlink_metadata(&remote).is_ok_and(|m| m.file_type().is_symlink());
    if store::own_config_dir().is_none() && !linked && own(&remote)? {
        plan.theirs = crate::remote::anothers_files(&remote);
        if plan.theirs.is_empty() {
            for file in crate::remote::own_files(&remote) {
                plan.paths.push((file, "your login to a hosting service (`taskman remote`)"));
            }
            plan.remote_dir = Some(remote);
        }
    }
    plan.paths = outermost(std::mem::take(&mut plan.paths));
    for a in &config.accounts {
        if let Some(name) = keychain::name_of(&a.token)
            && !plan.items.iter().any(|i| i == name)
        {
            plan.items.push(name.to_string());
        }
    }
    match remote_item {
        Some(PurgeItem::Delete(name)) if !plan.items.contains(&name) => plan.items.push(name),
        Some(PurgeItem::LookFor { name, unsure }) => plan.look_for = Some((name, unsure)),
        _ => {}
    }
    Ok(())
}

/// `paths` without those inside another of them, or listed before: the state folder may hold the
/// config file, or be the config folder, each maybe spelled through a link.
fn outermost<T>(paths: Vec<(PathBuf, T)>) -> Vec<(PathBuf, T)> {
    let all: Vec<PathBuf> = paths.iter().map(|(p, _)| resolved(p)).collect();
    let mut kept: Vec<(PathBuf, T)> = Vec::new();
    for (p, what) in paths {
        let r = resolved(&p);
        let inside = all.iter().any(|q| *q != r && r.starts_with(q));
        if !inside && !kept.iter().any(|(k, _)| resolved(k) == r) {
            kept.push((p, what));
        }
    }
    kept
}

/// `p` with the links above it resolved, but not `p` itself if it's one: the same file or folder
/// whichever way its parents are spelled, never what a link leads to.
fn resolved(p: &Path) -> PathBuf {
    match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) => real(dir).join(name),
        _ => p.to_path_buf(),
    }
}

/// `p` as `~/...` when it's under the home folder, whichever way either is spelled: the
/// program's path has its links resolved (`current_exe`), and $HOME may be reached through a link
/// (macOS's /var is /private/var).
fn tilde(p: &Path) -> String {
    store::tilde(&under(p, &store::home()))
}

/// `p` spelled through `home` when it's under it, whichever way either is spelled, as the user
/// typed it; otherwise as it is.
fn under(p: &Path, home: &Path) -> PathBuf {
    if p.starts_with(home) {
        return p.to_path_buf();
    }
    match resolved(p).strip_prefix(real(home)) {
        Ok(rest) => home.join(rest),
        Err(_) => p.to_path_buf(),
    }
}

/// The running program, links resolved: Ok when it's taskman's to remove, a copy the install
/// script or `taskman update` put there (one `taskman update` would replace), else why it stays.
/// A copy installed another way is removed that way, so it's left rather than guessed at. None
/// when it can't be found, as when an update replaced it.
fn program() -> Option<Result<PathBuf, String>> {
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let installs = update::installs(
        &exe,
        &update::cargo_bin(),
        update::released(),
        update::writable(exe.parent()?),
    );
    Some(stays(installs, &exe).map_or(Ok(exe), Err))
}

/// Why the program at `exe` stays, installed as `installs` says, and how to remove it.
fn stays(installs: Installs, exe: &Path) -> Option<String> {
    let shown = tilde(exe);
    Some(match installs {
        Installs::Yes => return None,
        Installs::DevBuild => {
            format!(
                "the program, {shown}: built from source, not downloaded from a release, so remove it the way it was installed (with your package manager, or `cargo clean` in its checkout), or delete it if it's a copy"
            )
        }
        Installs::Cargo => {
            "the program, installed with cargo: remove it with `cargo uninstall taskman-app`".into()
        }
        Installs::Homebrew => {
            "the program, installed with Homebrew: remove it with `brew uninstall taskman`".into()
        }
        Installs::ReadOnly => format!(
            "the program, {shown}: taskman can't write to its folder, so remove it the way it was installed (a package manager, or sudo rm)"
        ),
    })
}

/// The worktrees taskman made for the tickets it has that are still there, with their
/// repositories.
fn worktrees(saved: &Saved) -> Vec<(PathBuf, PathBuf)> {
    let mut out: Vec<(PathBuf, PathBuf)> = Vec::new();
    for t in &saved.tickets {
        let w = (t.repo.clone(), t.cwd.clone());
        if t.created_worktree
            && real(&t.cwd) != real(&t.repo)
            && t.cwd.is_dir()
            && !out.contains(&w)
        {
            out.push(w);
        }
    }
    out
}

/// Lists what goes and what stays; with `purge`, the data goes.
fn print(plan: &Plan, keychain: &Keychain, purge: bool, service: Option<&service::Installed>) {
    let service =
        service.map(|s| format!("its background service, stopping it first: {}", tilde(s.file())));
    match (&plan.program, service) {
        (Some(exe), None) => out!("taskman uninstall removes the program: {}\n", tilde(exe)),
        (Some(exe), Some(service)) => {
            out!("taskman uninstall removes the program: {}", tilde(exe));
            out!("and {service}\n");
        }
        (None, Some(service)) => out!("taskman uninstall removes {service}\n"),
        (None, None) => {}
    }
    if let Some(e) = &plan.refused {
        out!("Your data and tokens stay: {e}\n");
    }
    if plan.has_data() {
        if purge {
            out!("With --purge, it also removes your data and tokens:");
        } else {
            out!(
                "Your data and tokens, kept for a reinstall unless you remove them too (--purge):"
            );
        }
        for (path, what) in &plan.paths {
            out!("  - {what}: {}", tilde(path));
        }
        if !plan.items.is_empty() {
            let items: Vec<String> =
                plan.items.iter().map(|i| format!("{} {i}", keychain::SERVICE)).collect();
            out!("  - the tokens saved in your {}: {}", keychain.label(), items.join(", "));
        }
        if let Some((name, _)) = plan.may_be_in_keychain() {
            out!(
                "  - your login to a hosting service, if your {} has it: {} {name}",
                keychain.label(),
                keychain::SERVICE
            );
        }
        out!("");
    }
    out!("It leaves what's yours:");
    if let Some(why) = &plan.program_stays {
        out!("  - {why}");
    }
    out!("  - your repositories and branches");
    out!(
        "  - Claude Code's and Codex's own folders (~/.claude, ~/.codex), with the sessions' conversations"
    );
    if !plan.worktrees.is_empty() {
        out!(
            "  - the worktrees taskman made that are still there; once you've kept what you need from one, remove it from its repository:"
        );
        for (repo, worktree) in &plan.worktrees {
            out!(
                "      git -C {} worktree remove {}",
                resume::quote(&repo.display().to_string()),
                resume::quote(&worktree.display().to_string())
            );
        }
    }
    if let Some(e) = &plan.unread {
        out!("  - the worktrees taskman made, which it can't list: {e}");
    }
    for file in &plan.theirs {
        out!("  - a file of yours by a name `taskman remote` uses: {}", tilde(file));
    }
    let dir = plan.program.as_ref().and_then(|exe| exe.parent());
    let fish = std::env::var("SHELL").is_ok_and(|s| s.ends_with("/fish"));
    // fish_add_path keeps the folder as typed, through $HOME, not with its links resolved as the
    // program's path is (/var/home on some systems, /private/var on macOS).
    let typed = dir.map(|d| (tilde(d), under(d, &store::home()).display().to_string()));
    for line in shell_lines(typed, fish) {
        out!("  - {line}");
    }
}

/// What the user may have added to their shell for taskman: tokens, and the program's folder
/// (`dir`, as shown and as typed) on PATH. fish keeps both in universal variables rather than a
/// startup file: `fish_add_path`, which the install script suggests, adds the folder to
/// `$fish_user_paths`, a universal variable by default. The line that takes it out covers that,
/// not a global one (`fish_add_path -g`, which a line in config.fish sets again in each shell).
/// It runs in a fish of its own, which erases the global there first (`set -eg`), so that
/// `contains -i` reads the universal list it erases from, not a global that hides it. Not
/// `fish -N`: with no config, fish loads no universal variables either. It compares the folder as
/// text, not as a pattern, and changes nothing when it isn't there; the folder comes as an
/// argument, so it's quoted once, for the fish the user types it into. Tried in fish 3.7.0, the
/// line passed to `fish -c` from a fish that loaded the config, and once typed into `fish -i`:
/// the named folder goes and nothing else, also with a global list in config.fish, which stays.
/// A `fish_add_path` line in config.fish puts the folder back in each new shell, so the next line
/// says to remove that too.
fn shell_lines(dir: Option<(String, String)>, fish: bool) -> Vec<String> {
    if !fish {
        let path = dir.map(|(shown, _)| format!(", and the PATH line for {shown}"));
        return vec![format!(
            "lines you added to your shell's startup file: an `export …_TOKEN=` or `export …_API_KEY=` line{}",
            path.unwrap_or_default()
        )];
    }
    let mut lines = vec![
        "fish variables you set: a `set -Ux …_TOKEN` or `…_API_KEY` (or a `set -x` line in ~/.config/fish/config.fish)".to_string(),
    ];
    if let Some((shown, dir)) = dir {
        let dir = fish_quote(&dir);
        lines.push(format!(
            "{shown} in $fish_user_paths, if fish_add_path put it there: fish -c 'set -eg fish_user_paths; set -l i (contains -i -- $argv[1] $fish_user_paths); and set -Ue fish_user_paths[$i]' {dir}"
        ));
        lines.push(format!(
            "a `fish_add_path` line for {shown} in ~/.config/fish/config.fish, if you put one there: it adds the folder back in each new shell"
        ));
    }
    lines
}

/// `s` as one word for fish: inside its single quotes, `\\` and `\'` are escapes, unlike sh's.
fn fish_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Asks `question` on the terminal; anything but yes is no.
fn confirm(question: &str) -> Result<bool, String> {
    let mut stdout = std::io::stdout().lock();
    let _ = write!(stdout, "\n{question} [y/N] ");
    let _ = stdout.flush();
    drop(stdout);
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|e| format!("couldn't read the answer: {e}"))?;
    Ok(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// Looks for `taskman remote`'s keychain item `name`, which its folder didn't vouch for, and
/// deletes it if it's there, saying so. Run only for a purge, so a plain uninstall never asks the
/// keychain. Whether it may still be there (`may_remain`).
fn remote_item(
    keychain: &Keychain,
    name: &str,
    unsure: bool,
    failed: &mut impl FnMut(String),
) -> bool {
    let item = format!("{} {name}", keychain::SERVICE);
    let found = crate::remote::look_for(keychain, name);
    if let Some(line) = may_remain(keychain, &found, unsure, name) {
        eprintln!("taskman uninstall: {line}");
        return true;
    }
    match found {
        Found::No | Found::NoProgram => {}
        Found::Unreachable => failed(format!(
            "your {} couldn't be reached: if {item} is there, delete it with {}",
            keychain.label(),
            keychain.delete_command(name)
        )),
        Found::Yes => match keychain.delete(name) {
            Ok(()) => out!("Deleted {item} from your {}", keychain.label()),
            Err(e) => failed(format!("{e}; delete it with {}", keychain.delete_command(name))),
        },
    }
    false
}

/// What to say when item `name` wasn't `found` where the folder couldn't be read (`unsure`), so
/// it may still be there: secret-tool finds none for a dismissed unlock prompt too, and with no
/// keychain program installed, nothing could be looked for.
fn may_remain(keychain: &Keychain, found: &Found, unsure: bool, name: &str) -> Option<String> {
    let item = format!("{} {name}", keychain::SERVICE);
    match found {
        _ if !unsure => None,
        Found::No if !keychain.none_is_sure() => Some(format!(
            "your {} showed no {item}; if you dismissed its unlock prompt, it's still there: \
             delete it with {}",
            keychain.label(),
            keychain.delete_command(name)
        )),
        Found::NoProgram => Some(format!(
            "{} isn't installed, so taskman couldn't look in your {} for {item}; if a login kept \
             it there, it's still there",
            keychain.tool(),
            keychain.label()
        )),
        _ => None,
    }
}

/// Removes the program `plan` found, and with `purge` the data and tokens, the program last,
/// saying what it did. Carries on past a failure, and says what's left and how to remove it. True
/// when everything went.
fn remove(plan: &Plan, keychain: &Keychain, purge: bool) -> bool {
    out!("");
    let mut ok = true;
    let mut failed = |what: String| {
        ok = false;
        eprintln!("taskman uninstall: {what}");
    };
    let none = Plan::default();
    let data = if purge { plan } else { &none };
    // First, while config.json still names them.
    for name in &data.items {
        match keychain.delete(name) {
            Ok(()) => out!("Deleted {} {name} from your {}", keychain::SERVICE, keychain.label()),
            Err(e) => failed(format!("{e}; delete it with {}", keychain.delete_command(name))),
        }
    }
    let mut left = false;
    if let Some((name, unsure)) = &data.look_for
        && (data.theirs.is_empty() || crate::remote::has_item(keychain, name))
    {
        left = remote_item(keychain, name, *unsure, &mut failed);
    }
    for (path, _) in &data.paths {
        // A link isn't a folder here, so a link is removed, never followed; and remove_dir_all
        // removes the links inside a folder rather than what they lead to.
        let dir = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        let removed = if dir { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
        match removed {
            Ok(()) => out!("Removed {}", tilde(path)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failed(format!("couldn't remove {}: {e}", tilde(path))),
        }
    }
    // Only when nothing else is in it.
    for dir in [&data.tokens_dir, &data.remote_dir].into_iter().flatten() {
        if std::fs::remove_dir(dir).is_ok() {
            out!("Removed {}", tilde(dir));
        }
    }
    // Linux and macOS both let a running program's file go: the process keeps what it runs until
    // it ends, and the name is free at once.
    if let Some(exe) = &plan.program {
        match std::fs::remove_file(exe) {
            Ok(()) => out!("Removed {}", tilde(exe)),
            Err(e) => failed(format!("couldn't remove {}: {e}", tilde(exe))),
        }
    }
    let guide = format!("{}/blob/main/docs/guide.md#uninstall", env!("CARGO_PKG_REPOSITORY"));
    if !ok {
        eprintln!(
            "taskman uninstall: the rest is removed. For what's left, see Uninstall in the guide: {guide}"
        );
    } else if left && plan.program.is_none() {
        out!(
            "Removed your data and tokens, but for the login your keyring may still have, as \
             above; the program stays, as above."
        );
    } else if left {
        out!("taskman is uninstalled, but for the login your keyring may still have, as above.");
    } else if plan.program.is_none() {
        out!("Removed your data and tokens; the program stays, as above.");
    } else if !purge && plan.has_data() {
        out!(
            "taskman is uninstalled. Your data and tokens stay where they are, listed above; to remove them later, see Uninstall in the guide: {guide}"
        );
    } else {
        out!("taskman is uninstalled.");
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_that_may_remain_is_said_only_where_it_may() {
        let keychain = Keychain::os();
        let say = |found: Found, unsure: bool| may_remain(&keychain, &found, unsure, "remote-a1");
        // Where the folder vouched, none found is none there.
        for found in [Found::No, Found::NoProgram, Found::Yes, Found::Unreachable] {
            assert_eq!(say(found, false), None);
        }
        // With no keychain program, nothing could be looked for, and nothing could ask to unlock.
        let line = say(Found::NoProgram, true).unwrap();
        assert!(line.contains("couldn't look in your"), "{line}");
        assert!(!line.contains("unlock") && !line.contains("delete it with"), "{line}");
        let line = say(Found::No, true);
        assert_eq!(line.is_some(), !keychain.none_is_sure());
        if let Some(line) = line {
            assert!(line.contains("if you dismissed its unlock prompt"), "{line}");
        }
    }

    /// The program's path comes with its links resolved; the folder on PATH is as typed, through
    /// $HOME, which may itself be reached through a link (/home → /var/home).
    #[test]
    fn a_path_under_a_linked_home_is_spelled_through_it() {
        let dir = crate::store::scratch::dir().join("uninstall-home");
        let _ = std::fs::remove_dir_all(&dir);
        let real_home = dir.join("var/home/ana");
        std::fs::create_dir_all(real_home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(dir.join("var/home"), dir.join("home")).unwrap();
        let home = dir.join("home/ana");
        let exe_dir = real(&real_home).join(".local/bin");
        assert_eq!(under(&exe_dir, &home), home.join(".local/bin"));
        assert_eq!(under(&home.join(".local/bin"), &home), home.join(".local/bin"));
        let elsewhere = real(&dir).join("opt/bin");
        assert_eq!(under(&elsewhere, &home), elsewhere);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// fish's single quotes take `\\` and `\'` as escapes, so both are escaped; a glob character
    /// needs nothing, as `contains` compares text.
    #[test]
    fn quotes_a_folder_for_fish() {
        assert_eq!(fish_quote("/home/tester/.local/bin"), "/home/tester/.local/bin");
        assert_eq!(fish_quote("/home/tester/my bin"), "'/home/tester/my bin'");
        assert_eq!(fish_quote(r"/home/tester/a\b"), r"'/home/tester/a\\b'");
        assert_eq!(fish_quote("/home/tester/it's"), r"'/home/tester/it\'s'");
        assert_eq!(fish_quote(r"/x/\'"), r"'/x/\\\''");
        assert_eq!(fish_quote("/home/tester/b*n?"), "'/home/tester/b*n?'");
        assert_eq!(fish_quote(""), "''");
    }

    /// fish keeps the PATH and the tokens in universal variables, not a startup file.
    #[test]
    fn says_where_each_shell_keeps_what_you_added() {
        let dir = || Some(("~/.local/bin".to_string(), "/home/tester/.local/bin".to_string()));
        assert_eq!(
            shell_lines(dir(), false),
            [
                "lines you added to your shell's startup file: an `export …_TOKEN=` or `export …_API_KEY=` line, and the PATH line for ~/.local/bin"
            ]
        );
        assert!(!shell_lines(None, false)[0].contains("PATH"));
        let fish = shell_lines(dir(), true);
        assert!(fish[0].starts_with("fish variables you set: a `set -Ux …_TOKEN`"), "{fish:?}");
        assert_eq!(
            fish[1],
            "~/.local/bin in $fish_user_paths, if fish_add_path put it there: fish -c 'set -eg fish_user_paths; set -l i (contains -i -- $argv[1] $fish_user_paths); and set -Ue fish_user_paths[$i]' /home/tester/.local/bin"
        );
        let odd = Some(("~/my bin".to_string(), "/home/tester/my bin".to_string()));
        let odd = &shell_lines(odd, true)[1];
        let removes = "$fish_user_paths); and set -Ue fish_user_paths[$i]' '/home/tester/my bin'";
        assert!(odd.ends_with(removes), "{odd}");
        assert_eq!(
            fish[2],
            "a `fish_add_path` line for ~/.local/bin in ~/.config/fish/config.fish, if you put one there: it adds the folder back in each new shell"
        );
        assert!(fish.iter().all(|l| !l.contains("startup file")), "{fish:?}");
        assert_eq!(shell_lines(None, true).len(), 1);
    }

    #[test]
    fn reads_yes_and_purge_and_refuses_the_rest() {
        let args = |a: &[&str]| parse_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let read = |yes, purge| Ok(Args { yes, purge });
        assert_eq!(args(&[]), read(false, false));
        assert_eq!(args(&["--yes"]), read(true, false));
        assert_eq!(args(&["-y"]), read(true, false));
        assert_eq!(args(&["--purge"]), read(false, true));
        assert_eq!(args(&["--purge", "--yes"]), read(true, true));
        assert!(args(&["--yes=no"]).unwrap_err().contains("--yes takes no value"));
        assert!(args(&["--force"]).unwrap_err().starts_with("unknown option --force\n\nUsage:"));
        assert!(args(&["all"]).unwrap_err().starts_with("unknown argument all\n\nUsage:"));
    }

    #[test]
    fn keeps_only_the_outermost_paths() {
        let p = |s: &str| (PathBuf::from(s), ());
        let kept =
            |v: Vec<(PathBuf, ())>| outermost(v).into_iter().map(|(p, ())| p).collect::<Vec<_>>();
        let paths = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            kept(vec![p("/c/config.json"), p("/s/taskman"), p("/s/taskman/config.json")]),
            paths(&["/c/config.json", "/s/taskman"])
        );
        // The same folder twice, and a folder that only shares a prefix with another.
        assert_eq!(
            kept(vec![p("/x/taskman"), p("/x/taskman"), p("/x/taskman-old")]),
            paths(&["/x/taskman", "/x/taskman-old"])
        );
        // Spelled through a link above it, as macOS's /var is /private/var. Its scratch folder is
        // there already; elsewhere, `top` stands behind a link too.
        let dir = store::scratch::dir();
        let top = dir.join("top");
        std::fs::create_dir_all(dir.join("top-real")).unwrap();
        std::os::unix::fs::symlink(dir.join("top-real"), &top).unwrap();
        let (real, link) = (top.join("real"), top.join("link"));
        std::fs::create_dir_all(real.join("taskman")).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (state, config) = (real.join("taskman"), link.join("taskman/config.json"));
        let (state_p, config_p) = ((state.clone(), ()), (config.clone(), ()));
        // What's kept is each path as it was given, never a resolved spelling.
        assert_eq!(kept(vec![config_p, state_p]), vec![state.clone()]);
        assert_eq!(kept(vec![(link.join("taskman"), ()), (state, ())]), vec![link.join("taskman")]);
        // The links above a path are resolved, the path itself never is: a link isn't the folder
        // it leads to.
        let above = top.canonicalize().unwrap();
        assert_ne!(above, top);
        assert_eq!(resolved(&link), above.join("link"));
        assert_eq!(resolved(&real.join("taskman")), above.join("real/taskman"));
    }

    #[test]
    fn leaves_a_program_installed_another_way() {
        let exe = Path::new("/opt/taskman/bin/taskman");
        assert_eq!(stays(Installs::Yes, exe), None);
        for (installs, says) in [
            (Installs::Cargo, "cargo uninstall taskman-app"),
            (Installs::Homebrew, "brew uninstall taskman"),
            (Installs::DevBuild, "cargo clean"),
            (Installs::ReadOnly, "the way it was installed"),
        ] {
            let why = stays(installs, exe).unwrap();
            assert!(why.starts_with("the program") && why.contains(says), "{why}");
        }
    }

    #[test]
    fn lists_the_worktrees_taskman_made_that_are_there() {
        let dir = store::scratch::dir();
        let (repo, made, gone) = (dir.join("repo"), dir.join("repo-ENG-1"), dir.join("repo-ENG-2"));
        std::fs::create_dir_all(&made).unwrap();
        let ticket = |key: &str, cwd: &Path, created: bool| serde_json::json!({"key": key, "repo": repo, "cwd": cwd, "created_worktree": created});
        let saved: Saved = serde_json::from_value(serde_json::json!({"tickets": [
            ticket("ENG-1", &made, true),
            // Removed since, made by the user, and the main checkout.
            ticket("ENG-2", &gone, true),
            ticket("ENG-3", &made, false),
            ticket("ENG-4", &repo, true),
        ]}))
        .unwrap();
        assert_eq!(worktrees(&saved), vec![(repo.clone(), made.clone())]);
    }
}
