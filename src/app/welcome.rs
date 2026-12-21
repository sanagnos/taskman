//! The welcome screen's one key: with no projects yet, Enter adds the home folder as project
//! `home` and starts its first agent, `main`, in Claude, or Codex when only that's installed. Both
//! are made as the forms make them (`App::check_new_project`, `App::add_new_project`), so nothing
//! about them is special afterwards.
//!
//! It's never done without the key, and only for one meant for it: a plain press, once the screen
//! has been in view and the keyboard quiet for `QUIET`. An Enter that closed a dialog, one held
//! down or one typed ahead isn't. What follows it is held from the session (`App::arm_hold`) until
//! that has shown something and the keyboard has been quiet: its first question may be whether to
//! trust the folder, and that one is the user's to answer.

use super::projects::FirstAgent;
use super::sync::Msg;
use super::{ASK_ARMS, App, Mode};
use crate::keys;
use crate::store::{self, Cli};
use crossterm::event::{KeyEvent, KeyEventKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the screen has been in view, and the keyboard quiet, before Enter counts: longer than
/// a held key takes to repeat, 660 ms at most on the common desktops. taskman can't tell a repeat
/// from a press, as it doesn't ask the terminal for event types.
const QUIET: Duration = Duration::from_millis(750);

/// How long at most keys wait for the session Enter started to show something, so one that shows
/// nothing can still be typed into.
pub(super) const STARTS_WITHIN: Duration = Duration::from_secs(10);

/// Which CLI Enter starts, as far as it's known.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Found {
    /// Not looked for yet, or being looked for: `looking` tells.
    Unknown,
    Cli(Cli),
    /// None is installed.
    Missing,
}

pub struct Welcome {
    pub found: Found,
    looking: bool,
    /// Enter was pressed and waits for the lookup.
    asked: bool,
    /// Since when the screen has been in view with no dialog over it; None while it isn't.
    shown: Option<Instant>,
    /// When the last key or paste came, on any screen.
    typed: Option<Instant>,
    /// Looks for the CLI to start, on a thread; tests swap it so they don't go by what's installed.
    pub(super) find: Arc<dyn Fn() -> Option<Cli> + Send + Sync>,
    /// The user's home folder, None when HOME isn't set: `store::home` would give `/`.
    pub(crate) home: Option<PathBuf>,
}

impl Welcome {
    pub(super) fn new() -> Welcome {
        let set = cfg!(test) || std::env::var_os("HOME").is_some_and(|h| !h.is_empty());
        Welcome {
            found: Found::Unknown,
            looking: false,
            asked: false,
            shown: None,
            typed: None,
            find: Arc::new(|| Cli::ALL.into_iter().find(|c| c.installed())),
            home: set.then(store::home),
        }
    }

    /// The CLI Enter starts, or the default until the lookup is back, so the first frame waits for
    /// nothing; None when neither is installed.
    pub fn cli(&self) -> Option<Cli> {
        match self.found {
            Found::Cli(cli) => Some(cli),
            Found::Unknown => Some(Cli::default()),
            Found::Missing => None,
        }
    }

    /// Someone may have just started looking (`App::maybe_attached`): the screen counts as in view
    /// from now.
    pub(super) fn seen_from(&mut self, now: Instant) {
        self.shown = self.shown.map(|_| now);
    }

    /// For tests: the screen has been in view, and the keyboard quiet, for long enough.
    #[cfg(test)]
    pub(crate) fn arm(&mut self) {
        let before = Instant::now().checked_sub(QUIET);
        (self.shown, self.typed) = (self.shown.and(before), self.typed.and(before));
    }

    /// For tests: the last key came `ago`.
    #[cfg(test)]
    pub(crate) fn typed_ago(&mut self, ago: Duration) {
        self.typed = Instant::now().checked_sub(ago);
    }
}

/// The folder Enter adds as a project: `home`, resolved, given that `repo` is the folder a project
/// for it would have (`App::check_new_project`). Err when that's another: a repository home is
/// inside, or whose worktree it is, which the key doesn't say it would open.
fn home_itself(home: &Path, repo: &Path) -> Result<(), String> {
    if std::fs::canonicalize(home).is_ok_and(|h| h == repo) {
        return Ok(());
    }
    Err(format!(
        "Your home folder is part of the repository at {}, so it can't be a project of its own",
        crate::untrusted::path(repo)
    ))
}

impl App {
    /// Whether the welcome screen offers its key: there are no projects, nor sessions without one.
    pub fn welcoming(&self) -> bool {
        self.projects.is_empty() && self.tickets.is_empty()
    }

    /// Notes, as a frame is drawn, whether it shows the welcome screen with nothing over it.
    pub(crate) fn welcome_drawn(&mut self) {
        let shows = self.welcoming() && matches!(self.mode, Mode::Normal) && !self.prefix;
        self.welcome.shown =
            if shows { self.welcome.shown.or_else(|| Some(Instant::now())) } else { None };
    }

    /// Notes a key (`enter`: that one) or a paste, whatever it's for; true when it came after the
    /// welcome screen had been in view, and the keyboard quiet, for `QUIET`.
    pub(super) fn welcome_typed(&mut self, enter: bool) -> bool {
        let w = &mut self.welcome;
        // Anything else typed after the Enter that waits for the lookup takes it back.
        w.asked &= enter;
        let last = w.typed.replace(Instant::now());
        w.shown.is_some_and(|t| t.elapsed() >= QUIET) && last.is_none_or(|t| t.elapsed() >= QUIET)
    }

    /// Looks for an installed CLI in the background, once, for the welcome screen to name: PATH
    /// can hold folders on a slow mount. From `tick`.
    pub(super) fn welcome_looks(&mut self) {
        if self.welcoming() && self.welcome.found == Found::Unknown && !self.welcome.looking {
            self.look_for_cli();
        }
    }

    fn look_for_cli(&mut self) {
        self.welcome.looking = true;
        let find = self.welcome.find.clone();
        self.reporter().spawn(
            "looking for Claude Code and Codex".into(),
            move || Msg::CliFound(find()),
            // Not known: starting the default says what's wrong, if anything is.
            |_| Msg::CliFound(Some(Cli::default())),
        );
    }

    /// The lookup's answer: the screen names it, and an Enter that waited for it goes ahead, unless
    /// something else has come up since.
    pub(super) fn cli_found(&mut self, found: Option<Cli>) {
        let w = &mut self.welcome;
        w.looking = false;
        w.found = found.map_or(Found::Missing, Found::Cli);
        let asked = std::mem::take(&mut w.asked);
        if !asked || !self.welcoming() || !matches!(self.mode, Mode::Normal) || self.prefix {
            return;
        }
        match found {
            Some(cli) => self.start_at_home(cli),
            None => self.warn(
                "Neither Claude Code nor Codex is on taskman's PATH: install one, then press Enter",
            ),
        }
    }

    /// Enter on the welcome screen. `meant`: it came after a quiet moment (`welcome_typed`).
    pub(super) fn welcome_enter(&mut self, key: &KeyEvent, meant: bool) {
        if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
            return;
        }
        // Pressed twice, the first waiting for the lookup.
        if self.welcome.asked {
            return;
        }
        if !meant {
            // Said for one pressed as the screen came up, not for each repeat of a held key.
            const AGAIN: &str = "Press Enter again to start: that one came too soon";
            if self.toast.as_ref().is_none_or(|t| t.msg != AGAIN) {
                self.toast(AGAIN);
            }
            return;
        }
        match self.welcome.found {
            Found::Cli(cli) => self.start_at_home(cli),
            // Missing: it may have been installed since.
            Found::Unknown | Found::Missing => {
                self.welcome.asked = true;
                if !self.welcome.looking {
                    self.look_for_cli();
                }
            }
        }
    }

    /// Adds the home folder as project `home` with its agent `main` in `cli`, which the user lands
    /// in. Nothing is added when the folder can't be a project, and an error says why.
    fn start_at_home(&mut self, cli: Cli) {
        let added = self.home_project().and_then(|new| {
            let agent = FirstAgent { name: "main", cli, role: None };
            self.add_new_project(new, Some(agent), true)
        });
        match added {
            Ok(i) => {
                // A drag across the welcome screen would go on over the session.
                (self.selection, self.drag) = (None, None);
                if let Some(i) = i {
                    // The user's own ask for its session, as the Add form's is.
                    self.ask_for(i);
                }
                // As long as a dialog that opens by itself waits: a held key repeats only after
                // most of a second on some desktops, and the CLI may ask to trust the folder.
                self.tiles.starts_by = Some(Instant::now() + STARTS_WITHIN);
                self.arm_hold(ASK_ARMS);
                self.toast("Added project home, with its first agent, main");
            }
            Err(e) => self.error(format!("{e} · {} P adds another folder", keys::prefix())),
        }
    }

    fn home_project(&self) -> Result<super::projects::NewProject, String> {
        let home = self
            .welcome
            .home
            .as_deref()
            .ok_or("HOME isn't set, so taskman can't tell which folder is your home folder")?;
        let new = self.check_new_project(home, Some("home")).map_err(|e| e.to_string())?;
        home_itself(home, &new.repo)?;
        Ok(new)
    }
}
