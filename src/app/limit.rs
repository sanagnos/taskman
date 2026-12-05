//! The limit the user sets on a CLI's usage, in Settings → General: one row for each CLI the user
//! has sessions in, whatever its login. What the limit is counted in goes by what the login
//! reports (`Unit`), so Settings never asks which plan the user is on; and the one rule
//! (`App::limit_unit`) decides the row, the footer's estimate of the spend (`App::estimate`) and
//! so which limit is in use, so the three can't disagree.
//!
//! At a CLI's limit (`App::at_limit`) its sessions stop once their turns end, through the sleep
//! path (`sleep::Facts::held`), with work under way given an hour from when the limit was reached
//! (`sleep::WIND_DOWN`), and none starts (`App::start_session`), but for a session the user asked
//! for since (`App::ask_for`, `TicketView::asked`): see "A limit on usage" in docs/design.md.

use super::settings::{dollars_text, percent_label};
use super::toasts::Level;
use super::{App, TicketView};
use crate::store::{self, Cli};
use crate::{keys, limits};
use std::sync::atomic::Ordering;
use std::time::Instant;

/// What a limit on a CLI's usage is counted in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    /// A percent of the week's limit, for a login that reports usage limits.
    Percent,
    /// Dollars a month, for a login that reports none, where the CLI says what its sessions cost
    /// (`Cli::reports_cost`): the cap the footer's estimate is a share of.
    Dollars,
}

impl App {
    /// What the user's limit on `cli`'s usage is counted in. A percent once any reading of its
    /// limits has been merged, live or not: they're the truth for it from then on
    /// (`limits::Facts::line_with`). Dollars only on evidence: a response's cost seen
    /// (`cost_seen`) and no limits ever reported. A cap that's set is no evidence: the first
    /// version of the cap showed its fields to everyone, so a login with limits may have one.
    /// Until there's evidence it isn't known, and that's a percent: most logins report limits,
    /// and one that does is never shown a field in dollars.
    pub fn limit_unit(&self, cli: Cli) -> Unit {
        let dollars = cli.reports_cost() && self.cost_seen && !self.limits.reported(cli);
        if dollars { Unit::Dollars } else { Unit::Percent }
    }

    /// The CLIs whose limit Settings has a row for: each the user has sessions in. That's a
    /// listed ticket or agent that runs in it, a reading of its limits, or a limit set for it,
    /// which then stays in reach with its last session closed: also one set in the config file
    /// to what isn't a limit, which the row shows as none and a save then takes out. With none
    /// of those for any CLI, the one new sessions start in.
    fn limit_clis(&self) -> Vec<Cli> {
        let has = |cli: Cli| {
            self.tickets.iter().any(|tv| tv.t.cli == cli)
                || self.limits.reported(cli)
                || cli.limit(&self.config).is_some()
                || cli.limit_odd(&self.config)
                || (cli.reports_cost() && self.config.claude_cap().is_some())
        };
        let clis: Vec<Cli> = Cli::ALL.into_iter().filter(|cli| has(*cli)).collect();
        if clis.is_empty() { vec![Cli::default()] } else { clis }
    }

    /// The limit rows Settings shows, as things are now: each CLI in use (`limit_clis`) with
    /// what its limit is counted in. Settings takes them once, as it opens (`Settings::limits`).
    pub fn limit_rows(&self) -> Vec<(Cli, Unit)> {
        self.limit_clis().into_iter().map(|cli| (cli, self.limit_unit(cli))).collect()
    }

    /// Says, at start, which limits in the config file aren't values for them
    /// (`Config::odd_limits`): each is read as not set, where refusing the file would stop
    /// taskman from starting over one number. In one notice, and one that waits for the footer
    /// to be free (`App::unsaid`), from the first tick on: a limit the user believes is set and
    /// isn't must not go by unseen under another notice of the start, whichever is raised
    /// first. What to do comes before the keys, so a narrow footer cuts their names and not
    /// that: fix the file, or save General, which drops them. Not "set them in Settings": a
    /// login that reports limits has no row there for a cap in dollars.
    pub fn say_odd_limits(&mut self) {
        let odd = self.config.odd_limits();
        if !odd.is_empty() {
            self.unsaid = Some(format!(
                "Limits in {} not valid, so not in force · fix them in the file, or save Settings \
                 ({} ,) → General to drop them: {}",
                store::tilde(&store::config_path()),
                keys::prefix(),
                odd.join(", ")
            ));
        }
    }

    /// The percent of its week the user limits `cli` to, where that's the limit in use: what
    /// the footer marks the week by.
    pub fn percent_limit(&self, cli: Cli) -> Option<u8> {
        cli.limit(&self.config).filter(|_| self.limit_unit(cli) == Unit::Percent)
    }

    /// Whether `cli`'s usage has reached the limit the user set for it, at `now`: its week's
    /// live reading against the percent, or the month's spend against the cap, each by the
    /// number the footer shows (`limits::reached`, `limits::over`). With no limit set, and with
    /// no live reading (before a first response, from a week's reset to the next one, or a
    /// login that reports none), it hasn't: nothing stops on what isn't known. Nor on a reading
    /// with no reset time once it's an hour old (`limits::Facts::week_held`).
    pub fn at_limit(&self, cli: Cli, now: i64) -> bool {
        match self.limit_unit(cli) {
            Unit::Percent => cli.limit(&self.config).is_some_and(|limit| {
                self.limits.week_held(cli, now).is_some_and(|used| limits::reached(used, limit))
            }),
            Unit::Dollars => self.estimate(now).is_some_and(|e| e.cli == cli && limits::over(&e)),
        }
    }

    /// The limit in use for `cli` as it's said wherever it stops or holds a session: "80% of
    /// the week", or "$500 a month". Whoever is stopped can then tell which of the two it was,
    /// a cap they had forgotten included, and that it's theirs to change in Settings. It's said
    /// of a CLI at its limit (`limited`), which has one: `limit_tick` looks again before
    /// anything in a tick goes by it, so one changed or removed since holds nothing by then.
    pub fn limit_said(&self, cli: Cli) -> String {
        let said = match self.limit_unit(cli) {
            Unit::Percent => cli.limit(&self.config).map(|percent| percent_label(Some(percent))),
            Unit::Dollars => {
                self.config.claude_cap().map(|cap| format!("{} a month", dollars_text(cap)))
            }
        };
        said.unwrap_or_else(|| "none now".into())
    }

    /// Whether `cli` was at its limit when last looked (`limit_tick`).
    pub fn limited(&self, cli: Cli) -> bool {
        self.limited_since(cli).is_some()
    }

    /// When `cli` got to the limit it's at, as this run saw it: what the hour that work under
    /// way is given counts from (`sleep::WIND_DOWN`).
    pub(super) fn limited_since(&self, cli: Cli) -> Option<Instant> {
        self.limited.iter().find(|(c, _)| *c == cli).map(|(_, at)| *at)
    }

    /// Whether `tv`'s session is held by its CLI's limit: at the limit, only a session the user
    /// asked for since starts, and only that one stays up past its turn's end.
    pub fn held(&self, tv: &TicketView) -> bool {
        self.limited(tv.t.cli) && !tv.asked
    }

    /// Whether `tv`'s session is down and held (`held`), waiting for the user: its pane says
    /// why, and Enter there starts it.
    pub fn waits_at_limit(&self, tv: &TicketView) -> bool {
        self.held(tv) && tv.dormant() && !tv.waiting() && tv.away.is_none()
    }

    /// Why a session of `cli` isn't started for another session that asked (`taskman wake`).
    pub(super) fn limit_refusal(&self, cli: Cli) -> String {
        format!(
            "{} is at the usage limit the user set in taskman ({}), where sessions stop and \
             none starts until usage is under it again or the user starts one",
            cli.label(),
            self.limit_said(cli)
        )
    }

    /// Looks at which CLIs are at their limit at `now`, and says so once as each gets there
    /// and as each comes back under (`limit_look`, `say_limits`). What then stops and what
    /// doesn't start go by `limited`, so they change only in a look.
    pub(super) fn limit_tick(&mut self, now: i64) {
        let said = self.limit_look(now);
        self.say_limits(said);
    }

    /// Raises what a look at the limits had to say (`limit_look`), in its order.
    pub(super) fn say_limits(&mut self, said: Vec<(Level, String)>) {
        for (level, msg) in said {
            self.toast_at(level, msg);
        }
    }

    /// The look itself: sets `limited`, and returns the toasts for the caller to raise once
    /// nothing it does next would take their place (`take_inbox`). One for all that got there
    /// in this look, as a second would take the first's place.
    pub(super) fn limit_look(&mut self, now: i64) -> Vec<(Level, String)> {
        let (mut reached, mut lifted) = (Vec::new(), Vec::new());
        for cli in Cli::ALL {
            let (at, was) = (self.at_limit(cli, now), self.limited(cli));
            if at == was {
                continue;
            }
            self.dirty.store(true, Ordering::Relaxed);
            if at {
                // From here its sessions' work under way has `sleep::WIND_DOWN`: one clock for
                // this time at the limit, which nothing but coming back under it ends.
                self.limited.push((cli, Instant::now()));
                reached.push(cli);
            } else {
                self.limited.retain(|(c, _)| *c != cli);
                // What the user asked for was for that time at the limit: the next starts anew.
                for tv in self.tickets.iter_mut().filter(|tv| tv.t.cli == cli) {
                    tv.asked = false;
                }
                lifted.push(cli);
            }
        }
        let names = |clis: &[Cli]| clis.iter().map(|c| c.label()).collect::<Vec<_>>().join(" and ");
        let mut out = Vec::new();
        if !lifted.is_empty() {
            // Its last reading still says it's there: an old one with no reset time, which
            // holds nothing any more (`limits::Facts::week_held`). Not "under": that isn't known.
            let unknown = |cli: &Cli| {
                self.percent_limit(*cli).is_some_and(|limit| {
                    self.limits.week(*cli, now).is_some_and(|used| limits::reached(used, limit))
                })
            };
            let (old, under): (Vec<Cli>, Vec<Cli>) = lifted.into_iter().partition(unknown);
            let mut said = Vec::new();
            if let [one] = under[..] {
                said.push(format!("{} is under its limit again", one.label()));
            } else if !under.is_empty() {
                said.push(format!("{} are under their limits again", names(&under)));
            }
            if !old.is_empty() {
                said.push(format!(
                    "{}'s last reading is an hour old with no reset time: its limit holds \
                     nothing until the next one",
                    names(&old)
                ));
            }
            let said = format!("{} · stopped sessions start when selected", said.join(" · "));
            out.push((Level::Info, said));
        }
        if !reached.is_empty() {
            let limits: Vec<String> = reached.iter().map(|cli| self.limit_said(*cli)).collect();
            let said = format!(
                "{} limit{} reached ({}): sessions stop after their turn · Enter in one to carry \
                 on",
                names(&reached),
                if reached.len() == 1 { "" } else { "s" },
                limits.join(", ")
            );
            out.push((Level::Warn, said));
        }
        out
    }

    /// The user asked for ticket `i`'s session: typed into it, started it with Enter or the
    /// restart key, or made it themselves (the forms, a fork, a request of an agent's that they
    /// approved). At its CLI's limit that keeps it up, or lets it start, until usage is back
    /// under the limit (`held`); otherwise it's nothing to keep, so a session used an hour
    /// before the limit is reached stops with the rest. What an agent does asks for nothing.
    pub(super) fn ask_for(&mut self, i: usize) {
        if let Some(tv) = self.tickets.get_mut(i)
            && self.limited.iter().any(|(cli, _)| *cli == tv.t.cli)
        {
            tv.asked = true;
        }
    }
}
