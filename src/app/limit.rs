//! The limit the user sets on a CLI's usage, in Settings → General: one row for each CLI the user
//! has sessions in, whatever its login. What the limit is counted in goes by what the login
//! reports (`Unit`), so Settings never asks which plan the user is on; and the one rule
//! (`App::limit_unit`) decides the row, the footer's estimate of the spend (`App::estimate`) and
//! so which limit is in use, so the three can't disagree.

use super::App;
use crate::store::{self, Cli};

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
    /// which then stays in reach with its last session closed. With none of those for any CLI,
    /// the one new sessions start in.
    fn limit_clis(&self) -> Vec<Cli> {
        let has = |cli: Cli| {
            self.tickets.iter().any(|tv| tv.t.cli == cli)
                || self.limits.reported(cli)
                || cli.limit(&self.config).is_some()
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

    /// Says, at start, which limits in the config file aren't a percent: each is read as no
    /// limit, where refusing the file would stop taskman from starting over one number.
    pub fn say_odd_limits(&mut self) {
        let odd: Vec<&str> = Cli::ALL
            .into_iter()
            .filter(|cli| cli.limit_odd(&self.config))
            .map(Cli::limit_key)
            .collect();
        if !odd.is_empty() {
            self.warn(format!(
                "{}: {} must be a whole number from 1 to 100; read as no limit",
                store::tilde(&store::config_path()),
                odd.join(" and ")
            ));
        }
    }
}
