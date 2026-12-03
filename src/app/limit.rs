//! The limit the user sets on a CLI's usage, in Settings → General: one row for each CLI the user
//! has sessions in, whatever its login. What the limit is counted in goes by what the login
//! reports (`Unit`), by the footer's own test, so Settings never asks which plan the user is on.

use super::App;
use crate::store::Cli;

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
    /// limits has been merged, as the footer shows limits rather than the estimate from then on
    /// (`limits::Facts::line_with`). Dollars only on evidence: a cap already set, or a response's
    /// cost seen with no limits (`cost_seen`). Until then it isn't known, and that's a percent:
    /// most logins report limits, and one that does is never shown a field in dollars.
    pub fn limit_unit(&self, cli: Cli) -> Unit {
        let dollars = cli.reports_cost()
            && !self.limits.reported(cli)
            && (self.config.claude_cap().is_some() || self.cost_seen);
        if dollars { Unit::Dollars } else { Unit::Percent }
    }

    /// The CLIs whose limit Settings has a row for: each the user has sessions in. That's a
    /// listed ticket or agent that runs in it, a reading of its limits, or a limit set for it,
    /// which then stays in reach with its last session closed. With none of those for any CLI,
    /// the one new sessions start in.
    pub fn limit_clis(&self) -> Vec<Cli> {
        let has = |cli: Cli| {
            self.tickets.iter().any(|tv| tv.t.cli == cli)
                || self.limits.reported(cli)
                || cli.limit(&self.config).is_some()
                || (cli.reports_cost() && self.config.claude_cap().is_some())
        };
        let clis: Vec<Cli> = Cli::ALL.into_iter().filter(|cli| has(*cli)).collect();
        if clis.is_empty() { vec![Cli::default()] } else { clis }
    }
}
