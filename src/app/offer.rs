//! The offer made as Sandbox is turned on for a project, or as a project whose default is off gets
//! its first sandboxed session (`sandbox::offer`): the dialog
//! that lists what Claude Code's folder lacks and the links it holds, and its answer. Yes makes the
//! entries; no makes nothing; either way the links are recorded as the user's, and the project's
//! Sandbox row says what its sessions' starts don't cover.

use super::{App, ConfigOffer, Mode, Msg, SettingsItem};
use crate::sandbox::offer;
use crate::store;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

impl App {
    /// Sandbox was just turned on for project `repo` and saved: shows the offer, or records the
    /// folder's links (none) at once when it lacks nothing and holds no link.
    pub(super) fn offer_config(&mut self, repo: &Path) {
        let cfg = store::Cli::Claude.home();
        if !cfg.is_dir() {
            return self.warn(format!(
                "Sandbox is on, but Claude Code's folder, {}, isn't there yet: start Claude Code \
                 once and log in, then turn Sandbox off and on again to make what it lacks",
                store::tilde(&cfg)
            ));
        }
        let found = offer::absent(&cfg).and_then(|absent| Ok((absent, offer::links(&cfg)?)));
        let (absent, links) = match found {
            Ok(found) => found,
            // Nothing's recorded: a start says what it finds there, and refuses at a link.
            Err(why) => return self.warn(format!("Sandbox is on, but {why}")),
        };
        self.show_offer(repo, cfg, absent, links, false);
    }

    fn show_offer(
        &mut self,
        repo: &Path,
        cfg: PathBuf,
        absent: Vec<&'static str>,
        links: Vec<(OsString, PathBuf)>,
        first: bool,
    ) {
        let shown = std::time::Instant::now();
        let view = super::Scroll::default();
        let repo = repo.to_path_buf();
        let offer = ConfigOffer { repo, cfg, absent, links, first, shown, view };
        if offer.absent.is_empty() && offer.links.is_empty() {
            return self.answer_offer(offer, false);
        }
        self.mode = Mode::OfferConfig(Box::new(offer));
    }

    /// The user just chose ticket `i` sandboxed, as it was added or restarted: its project's first
    /// sandboxed session, with the default off, gets the offer turning the default on makes, as
    /// nothing made it yet and a start refuses at a link that isn't recorded as the user's. Its
    /// session waits for the answer (`offering`). What can't be looked at is left for its start
    /// to say.
    pub(super) fn offer_first(&mut self, i: usize) {
        let t = &self.tickets[i].t;
        let repo = t.repo.clone();
        let default_off = self.project_of(t).is_some_and(|p| !self.projects[p].sandboxed);
        let others = (self.tickets.iter().enumerate())
            .any(|(j, tv)| j != i && tv.t.repo == repo && self.sandboxed(&tv.t));
        let worked = self.clones.iter().any(|r| r.owner.repo == repo);
        if !default_off || others || worked {
            return;
        }
        let cfg = store::Cli::Claude.home();
        if let (Ok(absent), Ok(links)) = (offer::absent(&cfg), offer::links(&cfg)) {
            self.show_offer(&repo, cfg, absent, links, true);
        }
    }

    /// Whether the offer open is for ticket `t`'s project, whose sandboxed sessions wait for its
    /// answer: their starts go by the links it records.
    pub(super) fn offering(&self, t: &store::Ticket) -> bool {
        matches!(&self.mode, Mode::OfferConfig(o) if o.repo == t.repo) && self.sandboxed(t)
    }

    /// What Claude Code's folder lacks, looked at on a worker at taskman's start, for the Sandbox
    /// row of each project with sandboxed sessions (`config_looked_at`): the offer's answer, from
    /// before this start, isn't kept.
    pub(crate) fn look_at_config(&self) {
        if !self.projects.iter().any(|p| self.sandboxes(p)) {
            return;
        }
        self.reporter().spawn(
            "looking at Claude Code's folder".into(),
            || {
                let cfg = store::Cli::Claude.home();
                let absent = offer::absent(&cfg).unwrap_or_default();
                Msg::ConfigAbsent(absent.into_iter().map(String::from).collect())
            },
            |_| Msg::ConfigAbsent(Vec::new()),
        );
    }

    /// What `look_at_config` found, for each project with sandboxed sessions that hasn't had an
    /// answer since.
    pub(super) fn config_looked_at(&mut self, absent: &[String]) {
        let repos: Vec<PathBuf> =
            (self.projects.iter()).filter(|p| self.sandboxes(p)).map(|p| p.repo.clone()).collect();
        for repo in repos {
            self.offer_absent.entry(repo).or_insert_with(|| absent.to_vec());
        }
    }

    /// The offer's answer, `yes` to make what's absent: the links are recorded either way, and the
    /// project's Sandbox row says what the folder still lacks. Settings shows the project again,
    /// when it was made from there.
    pub(super) fn answer_offer(&mut self, offer: ConfigOffer, yes: bool) {
        let Some(p) = self.projects.iter().position(|p| p.repo == offer.repo) else {
            self.mode = Mode::Normal;
            return;
        };
        // A name or target that isn't text can't be saved: a start refuses at that link.
        let links: Vec<(String, String)> = (offer.links.iter())
            .filter_map(|(n, t)| Some((n.to_str()?.to_string(), t.to_str()?.to_string())))
            .collect();
        let kept = links.len();
        let old = std::mem::replace(&mut self.projects[p].sandbox_links, links);
        if let Err(e) = self.try_save() {
            self.projects[p].sandbox_links = old;
            self.error(format!("Not saved: {e}"));
        }
        let folder = store::tilde(&offer.cfg);
        let made = if yes { offer::make(&offer.cfg, &offer.absent) } else { Ok(()) };
        match (&made, yes) {
            (Err(why), _) => self.error(format!("Not all made: taskman {why}")),
            // Only links were listed, and only OK asked.
            (Ok(()), _) if offer.absent.is_empty() => {
                if kept > 0 {
                    self.toast(format!(
                        "Kept {kept} link{} in {folder} as yours; each sandboxed start shows what \
                         they lead to",
                        if kept == 1 { "" } else { "s" }
                    ));
                }
            }
            (Ok(()), true) => self.toast(format!(
                "Made {} empty entr{} in {folder}; each sandboxed start covers them",
                offer.absent.len(),
                if offer.absent.len() == 1 { "y" } else { "ies" }
            )),
            (Ok(()), false) => self.toast(format!(
                "Nothing made in {folder}; turning Sandbox on in the project's settings \
                 offers it again"
            )),
        }
        let absent = offer::absent(&offer.cfg).unwrap_or_else(|_| offer.absent.clone());
        self.offer_absent.insert(offer.repo, absent.into_iter().map(String::from).collect());
        // Made from its settings, they show again; for a session, its pane.
        if !offer.first {
            self.settings_show(SettingsItem::Project(p), self.project_settings_form(p), false);
        }
    }
}
