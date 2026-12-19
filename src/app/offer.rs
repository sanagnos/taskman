//! The offer made as Sandbox is turned on for a project, or as a session of one whose default is
//! off is chosen sandboxed (`sandbox::offer`): the dialog that lists what Claude Code's folder
//! lacks and the links it holds, and its answer. Yes makes the entries; no makes nothing. From the
//! settings, the links are recorded as the user's either way; for a session, on a yes alone. The
//! project's Sandbox row says what its sessions' starts don't cover.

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
        let (view, seen) = (super::Scroll::default(), super::Seen::default());
        let repo = repo.to_path_buf();
        let offer = ConfigOffer { repo, cfg, absent, links, first, shown, view, seen };
        if offer.absent.is_empty() && offer.links.is_empty() {
            return self.answer_offer(offer, false);
        }
        self.mode = Mode::OfferConfig(Box::new(offer));
    }

    /// The user just chose ticket `i` sandboxed, as it was added or restarted, in a project whose
    /// default is off, where nothing made the offer turning it on makes. Asks about the links in
    /// Claude Code's folder that aren't kept as the user's, as a start refuses at one, and, for the
    /// project's first sandboxed session, about what the folder lacks. Any project's sandboxed
    /// session can write that folder, so a link may be one's: the dialog says so, and only a yes
    /// keeps it. Its session waits for the answer (`offering`). What can't be looked at, or kept (a
    /// name or target that isn't text), is left for its start to say.
    pub(super) fn offer_first(&mut self, i: usize) {
        let t = &self.tickets[i].t;
        let repo = t.repo.clone();
        let Some(p) = self.project_of(t).filter(|&p| !self.projects[p].sandboxed) else { return };
        let others = (self.tickets.iter().enumerate())
            .any(|(j, tv)| j != i && tv.t.repo == repo && self.sandboxed(&tv.t));
        let first = !others && !self.clones.iter().any(|r| r.owner.repo == repo);
        let cfg = store::Cli::Claude.home();
        let (Ok(mut absent), Ok(mut links)) = (offer::absent(&cfg), offer::links(&cfg)) else {
            return;
        };
        if !first {
            absent.clear();
        }
        let kept = &self.projects[p].sandbox_links;
        links.retain(|(n, t)| match (n.to_str(), t.to_str()) {
            // Refused as a link whatever it says: its start says what to do.
            (Some(offer::CREDENTIALS), _) => false,
            (Some(n), Some(t)) => !kept.iter().any(|(kn, kt)| kn == n && kt == t),
            _ => false,
        });
        if !absent.is_empty() || !links.is_empty() {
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

    /// The offer's answer, `yes` to make what's absent: the links are recorded either way, but for
    /// a session's (`offer_first`), whose yes keeps them too and whose no keeps none; and the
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
        let old = self.projects[p].sandbox_links.clone();
        let all = match (offer.first, yes) {
            (false, _) => links,
            // Only those not kept yet were listed: a yes adds them, in place of one by the same
            // name that said something else.
            (true, true) => {
                let mut all = old.clone();
                all.retain(|(n, _)| !links.iter().any(|(new, _)| new == n));
                all.extend(links);
                all
            }
            (true, false) => old.clone(),
        };
        self.projects[p].sandbox_links = all;
        let saved = self.try_save();
        if let Err(e) = &saved {
            self.projects[p].sandbox_links = old;
            self.error(format!("Not saved: {e}"));
        }
        let folder = store::tilde(&offer.cfg);
        let made = if yes { offer::make(&offer.cfg, &offer.absent) } else { Ok(()) };
        let links = if kept == 1 { "link" } else { "links" };
        match (&made, yes) {
            (Err(why), _) if offer.first && kept > 0 && saved.is_ok() => {
                self.error(format!(
                    "Kept {kept} {links} as yours, but not all made: taskman {why}"
                ));
            }
            (Err(why), _) if offer.first && kept > 0 => self.error(format!(
                "Couldn't save that the {links} in {folder} {} yours, so a sandboxed start refuses \
                 at one; and not all made: taskman {why}",
                if kept == 1 { "is" } else { "are" }
            )),
            (Err(why), _) => self.error(format!("Not all made: taskman {why}")),
            (Ok(()), false) if offer.first && kept > 0 => self.warn(format!(
                "Not kept as yours: {kept} {links} in {folder}. A sandboxed start refuses at one \
                 until it's gone, or kept by turning Sandbox on in the project's settings"
            )),
            // What didn't save was said.
            (Ok(()), _) if kept > 0 && saved.is_err() && offer.absent.is_empty() => {}
            (Ok(()), true)
                if offer.first && kept > 0 && saved.is_ok() && !offer.absent.is_empty() =>
            {
                self.toast(format!(
                    "Kept {kept} {links} in {folder} as yours, and made {} empty there",
                    offer.absent.len()
                ));
            }
            // Only links were listed, and only OK asked.
            (Ok(()), _) if offer.absent.is_empty() => {
                if kept > 0 {
                    self.toast(format!(
                        "Kept {kept} {links} in {folder} as yours; each sandboxed start shows what \
                         they lead to"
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
