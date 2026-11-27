//! The subscription's usage limits as the coding CLIs report them: how much of each window (five
//! hours, a week) the account has used, and when the window resets.
//!
//! Neither CLI has a command that prints them. Claude Code passes them to a status line command, so
//! its sessions start with one that saves them (`statusline`); Codex writes them with its token
//! counts into the session's rollout file, whose end its hooks read (`hook::run`). Both leave one
//! record beside the session's status file; the TUI's poll keeps each session's latest, and the
//! footer shows the newest for each CLI (`App::poll_status`, `Readings`). See "Usage limits" in docs/design.md.
//!
//! Both parsers read text another program wrote: anything odd or missing gives no reading, never
//! a wrong one. The record holds numbers and the CLI's name only: no prompt, message or path.

use crate::status_file::{lenient, lenient_value, write_whole};
use crate::store::Cli;
use crate::util;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

/// The windows' lengths in minutes, as Codex gives them; Claude Code names its two.
const FIVE_HOURS: i64 = 300;
const WEEK: i64 = 10080;

/// A percent used above this is no reading: both CLIs' can pass 100, by a little.
const MOST_USED: f64 = 1000.0;

/// How old a reading gets before the screen says its age: what Codex's own `/status` calls stale.
const OLD: i64 = 15 * 60;

/// How far past a window's length its reset can be from a reading, in seconds: Claude Code's
/// resets are on the hour, and Codex's wobble by a few seconds from line to line. A reset further
/// out isn't a reset time (a time in milliseconds, say), and the window is no reading.
const SLACK: i64 = 3600;

/// How far after now a reading's time can be before it's taken as from a clock that has since
/// been put back. Every reading on one machine is dated by the same clock, so a few seconds.
const FUTURE: i64 = 5;

/// How much of a rollout file's end is read for its last limits at first. A line with them
/// follows every model response, so they're near the end, unless a tool's output is long.
pub const TAIL_FIRST: u64 = 64 << 10;

/// The most of a rollout file's end that's read for them.
pub const TAIL: u64 = 1 << 20;

/// One limit: how much of a window is used.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Window {
    /// The window's length: 300 for the five hours, 10080 for the week.
    #[serde(default, deserialize_with = "lenient")]
    pub minutes: i64,
    /// When it resets, in seconds since the epoch, where the CLI said.
    #[serde(default, deserialize_with = "lenient")]
    pub resets_at: Option<i64>,
    /// Percent used. Both CLIs were seen giving whole numbers; Claude Code's docs show a fraction.
    #[serde(default, deserialize_with = "lenient")]
    pub used: f64,
}

impl Window {
    /// Whether it can be a limit as read at `at`: a length, a percent, and a reset no further
    /// out than the window's length allows.
    fn plausible(&self, at: i64) -> bool {
        let reach = at.saturating_add(self.secs()).saturating_add(SLACK);
        self.minutes > 0
            && (0.0..=MOST_USED).contains(&self.used)
            && self.resets_at.is_none_or(|r| r > 0 && r <= reach)
    }

    /// Its length in seconds. Records are others' text: any length must give a number.
    fn secs(&self) -> i64 {
        self.minutes.saturating_mul(60)
    }

    /// Whether, read at `at`, it still says anything at `now`: not past its reset, and not read
    /// so long ago that it has reset since, which a window with no reset time can't say.
    fn live(&self, at: i64, now: i64) -> bool {
        self.resets_at.is_none_or(|r| r > now) && now.saturating_sub(at) < self.secs()
    }
}

/// What a Codex session has used so far, from the line its limits are in. Kept for a budget to
/// measure a session by: a point of the week is too coarse for one.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
pub struct Tokens {
    #[serde(default, deserialize_with = "lenient")]
    pub cached_input: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub input: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub output: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub reasoning_output: u64,
    #[serde(default, deserialize_with = "lenient")]
    pub total: u64,
}

/// A session's latest reading of its account's limits (`<KEY>.limits` beside its status file).
///
/// Sessions run the installed binary, which can be newer or older than the TUI reading the file,
/// as with status files: add fields, never rename or remove them, and every field may be missing
/// or hold something else.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Reading {
    /// Claude Code's `cost.total_api_duration_ms`, which moves only when the session gets a
    /// response: what tells a new reading from the last one repeated (`confirmed`).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub api_ms: Option<u64>,
    /// When a response last brought it, in seconds since the epoch.
    #[serde(default, deserialize_with = "lenient")]
    pub at: i64,
    /// The CLI's label (`Cli::label`), as limits belong to its account.
    #[serde(default, deserialize_with = "lenient")]
    pub cli: String,
    /// Claude Code's `cost.total_cost_usd`: what the session has used at list prices, its
    /// subagents included. Shown nowhere yet; kept for a budget, as `Tokens` is.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Windows the session's readings held, with the same time and API time, that this one
    /// leaves out (`confirmed`).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<Window>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    /// Shortest first.
    #[serde(default, deserialize_with = "lenient")]
    pub windows: Vec<Window>,
}

impl Reading {
    /// The CLI whose account it's of; None for a label this release doesn't know.
    pub fn cli(&self) -> Option<Cli> {
        Cli::ALL.into_iter().find(|c| c.label() == self.cli)
    }
}

/// A window from what a CLI wrote, read at `at`: its percent under `used`, and `resets_at`. None
/// when it can't be a limit (`Window::plausible`).
fn window(v: &Value, used: &str, minutes: i64, at: i64) -> Option<Window> {
    let used = v.get(used)?.as_f64()?;
    let resets_at = match v.get("resets_at") {
        None | Some(Value::Null) => None,
        Some(r) => Some(r.as_i64()?),
    };
    Some(Window { minutes, resets_at, used }).filter(|w| w.plausible(at))
}

/// The limits in the input Claude Code gives a status line command, read at `now`: the input has
/// no time of its own. None for a session with no subscription, and before a session's first
/// response, which have no `rate_limits`.
pub fn parse_claude(input: &str, now: i64) -> Option<Reading> {
    let v: Value = serde_json::from_str(input).ok()?;
    let limits = v.get("rate_limits")?;
    // By name: a gateway's `spend_limit` counts dollars, not a share of the plan.
    let windows: Vec<Window> = [("five_hour", FIVE_HOURS), ("seven_day", WEEK)]
        .into_iter()
        .filter_map(|(name, minutes)| window(limits.get(name)?, "used_percentage", minutes, now))
        .collect();
    let cost = &v["cost"];
    (!windows.is_empty()).then(|| Reading {
        api_ms: cost["total_api_duration_ms"].as_u64(),
        at: now,
        cli: Cli::Claude.label().into(),
        cost_usd: cost["total_cost_usd"].as_f64().filter(|c| (0.0..1e9).contains(c)),
        held: vec![],
        tokens: None,
        windows,
    })
}

/// The limits in the last `token_count` line of `tail`, the end of a Codex rollout file, at the
/// time that line was written. Only the limits and the token totals are taken from the line
/// (its type, `limit_id` and time decide whether it's the one), and nothing from any other.
///
/// A line can carry another limit's numbers (a model's own, by `limit_id`), which say nothing of
/// the plan's, and a session's first lines have none: both are passed over for the line before. A
/// line of the plan's with no window is a session on an API key, which has no limits.
pub fn parse_codex(tail: &str) -> Option<Reading> {
    for line in tail.lines().rev() {
        // Most lines are a tool's output or a message, and long: don't parse them.
        if !line.contains("token_count") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let payload = &v["payload"];
        if v["type"] != "event_msg" || payload["type"] != "token_count" {
            continue;
        }
        let Some(limits) = payload["rate_limits"].as_object() else { continue };
        match limits.get("limit_id") {
            None | Some(Value::Null) => {}
            Some(Value::String(id)) if id == "codex" => {}
            Some(_) => continue,
        }
        let at = v["timestamp"].as_str().and_then(util::parse_ts).filter(|at| *at > 0)?;
        let mut windows: Vec<Window> = ["primary", "secondary"]
            .into_iter()
            .filter_map(|name| {
                let w = limits.get(name)?;
                window(w, "used_percent", w.get("window_minutes")?.as_i64()?, at)
            })
            .collect();
        windows.sort_by_key(|w| w.minutes);
        let total = &payload["info"]["total_token_usage"];
        let count = |name: &str| total[name].as_u64().unwrap_or(0);
        let tokens = total.is_object().then(|| Tokens {
            cached_input: count("cached_input_tokens"),
            input: count("input_tokens"),
            output: count("output_tokens"),
            reasoning_output: count("reasoning_output_tokens"),
            total: count("total_tokens"),
        });
        return (!windows.is_empty()).then(|| Reading {
            api_ms: None,
            at,
            cli: Cli::Codex.label().into(),
            cost_usd: None,
            held: vec![],
            tokens,
            windows,
        });
    }
    None
}

/// The last `most` bytes of the file at `path` as text, from its first whole line: only for a
/// regular file inside `folder`, the CLI's own. The path is whatever a hook's input says, so it's
/// resolved before it's checked, and opened without waiting, so a named pipe is never read.
pub fn tail(path: &Path, folder: &Path, most: u64) -> Option<String> {
    let real = std::fs::canonicalize(path).ok()?;
    let folder = std::fs::canonicalize(folder).ok()?;
    if !real.starts_with(&folder) {
        return None;
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(&real)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let from = meta.len().saturating_sub(most);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(most).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(match text.split_once('\n') {
        Some((_, rest)) if from > 0 => rest.to_string(),
        _ if from > 0 => String::new(),
        _ => text.into_owned(),
    })
}

/// Where the session whose status file is `status` keeps its reading.
pub fn file(status: &Path) -> PathBuf {
    status.with_extension("limits")
}

/// A reading from a record's text. None when it isn't a JSON object, or names no window that
/// can be a limit as of its time.
fn parse_record(text: &str) -> Option<Reading> {
    let v @ Value::Object(_) = serde_json::from_str::<Value>(text).ok()? else { return None };
    let mut reading: Reading = lenient_value(v);
    let at = reading.at;
    reading.windows.retain(|w| w.plausible(at));
    reading.held.retain(|w| w.plausible(at));
    reading.windows.sort_by_key(|w| w.minutes);
    (!reading.windows.is_empty()).then_some(reading)
}

/// The reading at `path`, if there's one to read.
pub fn read(path: &Path) -> Option<Reading> {
    parse_record(&std::fs::read_to_string(path).ok()?)
}

/// `new` as it's saved over `prev`, the session's reading before. Claude Code runs a status line
/// command again with nothing new from the API (a timer, a changed mode, a window reaching its
/// reset, which it then drops), and passes on what its session's last response brought, however
/// long ago. Its input has no time, so the reading is dated when it's read
/// (`Cli::limits_dated_when_read`), and a reading that says nothing new keeps the time it was
/// first seen: the same API time (`api_ms`, or none both times), and only windows this record
/// has held, with the same numbers, since that time. A window that has gone is no news: Claude
/// Code drops one at its reset (its docs say so; it was never seen to send it back with no
/// response since, but that can't be ruled out, so a window gone is remembered in `held`, and
/// its coming back is no news either). A percent or a reset that changed is news, whatever the
/// API time says. A Codex reading has the time of its line, which stands.
fn confirmed(prev: Option<&Reading>, mut new: Reading) -> Reading {
    let Some(prev) = prev else { return new };
    let known: Vec<&Window> = prev.windows.iter().chain(&prev.held).collect();
    if new.cli().is_some_and(Cli::limits_dated_when_read)
        && (prev.api_ms, &prev.cli) == (new.api_ms, &new.cli)
        && new.windows.iter().all(|w| known.contains(&w))
    {
        new.at = prev.at;
        new.held = known.into_iter().filter(|w| !new.windows.contains(w)).cloned().collect();
    }
    new
}

/// Saves `reading` as the latest of the session whose status file is `status`, written whole. A
/// reading that changes nothing isn't written, so the TUI doesn't read it again.
pub fn save(status: &Path, reading: Reading) -> std::io::Result<()> {
    let path = file(status);
    let prev = read(&path);
    let reading = confirmed(prev.as_ref(), reading);
    if prev.as_ref() == Some(&reading) {
        return Ok(());
    }
    write_whole(&path, &serde_json::to_string(&reading)?)
}

/// Each session's latest reading, by its status file, from which the footer shows the newest for
/// each CLI: every session of one taskman runs its CLI with the same login, so that's the
/// account's. Kept whole rather than as the newest alone, which is worked out again each time it's
/// shown, with the time then: so the answer never depends on the order the records were read in,
/// and a reading passed over while the clock was wrong is chosen again once it's right.
///
/// A reading whose session goes (its ticket closed, an agent renamed, its record gone) is kept,
/// the best of those gone for each CLI (`gone`): use only grows within a window, so it's still
/// the best fact about the account, and showing an older one instead would understate the use. It
/// takes part by the same rule until a newer reading outranks it or its windows reset. It lives in
/// memory only, so a restart of taskman forgets it.
#[derive(Default)]
pub struct Readings {
    sessions: Vec<(PathBuf, Reading)>,
    gone: Vec<Reading>,
}

impl Readings {
    /// `reading` as the latest of the session whose status file is `session`, at `now`, or none,
    /// when its record is gone or unreadable. Returns whether that changed anything.
    pub fn set(&mut self, session: &Path, reading: Option<Reading>, now: i64) -> bool {
        let at = self.sessions.iter().position(|(s, _)| s == session);
        match (at, reading) {
            (Some(i), Some(r)) if self.sessions[i].1 == r => false,
            (Some(i), Some(r)) => {
                self.sessions[i].1 = r;
                true
            }
            (None, Some(r)) => {
                self.sessions.push((session.to_path_buf(), r));
                true
            }
            (Some(i), None) => {
                let (_, r) = self.sessions.remove(i);
                self.keep_gone(r, now);
                true
            }
            (None, None) => false,
        }
    }

    /// Lets go of the sessions `keep` doesn't name, at `now`, as when their ticket is closed:
    /// their readings are kept as gone. Returns whether any went.
    pub fn retain(&mut self, keep: impl Fn(&Path) -> bool, now: i64) -> bool {
        let (stay, go): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.sessions).into_iter().partition(|(s, _)| keep(s));
        self.sessions = stay;
        let went = !go.is_empty();
        for (_, r) in go {
            self.keep_gone(r, now);
        }
        went
    }

    /// Keeps `r`, whose session has gone, if it outranks the reading kept for its CLI at `now`.
    fn keep_gone(&mut self, r: Reading, now: i64) {
        match self.gone.iter_mut().find(|g| g.cli == r.cli) {
            Some(g) if rank(g, now) >= rank(&r, now) => {}
            Some(g) => *g = r,
            None => self.gone.push(r),
        }
    }

    /// The newest reading for each CLI at `now`, of those with a window that still says
    /// anything (`Window::live`). One dated more than a few seconds after now is from a clock
    /// that has since been put back (`FUTURE`): every reading on one machine is dated by the same
    /// clock. It ranks below any reading that isn't, whatever its date; otherwise the later date
    /// wins. Of two from the same second, the one ahead of every other by the window they share
    /// (`ahead`); failing that, the session's file, last. So the answer is the same whatever the
    /// order.
    fn newest(&self, now: i64) -> Vec<&Reading> {
        Cli::ALL
            .into_iter()
            .filter_map(|cli| {
                let all = self.sessions.iter().map(|(s, r)| (Some(s.as_path()), r));
                let all = all.chain(self.gone.iter().map(|r| (None, r)));
                let mine: Vec<(Option<&Path>, &Reading)> = all
                    .filter(|(_, r)| r.cli() == Some(cli))
                    .filter(|(_, r)| r.windows.iter().any(|w| w.live(r.at, now)))
                    .collect();
                let top = mine.iter().map(|(_, r)| rank(r, now)).max()?;
                let tied: Vec<&(Option<&Path>, &Reading)> =
                    mine.iter().filter(|(_, r)| rank(r, now) == top).collect();
                let ahead_of_all = tied
                    .iter()
                    .find(|(_, a)| tied.iter().all(|(_, b)| std::ptr::eq(*a, *b) || ahead(a, b)));
                let (_, r) = ahead_of_all.or_else(|| tied.iter().max_by_key(|(s, _)| *s))?;
                Some(*r)
            })
            .collect()
    }

    /// The limits as the footer shows them at `now`, in the longest form `room` columns hold. None
    /// with no reading, or once every window read has reset.
    pub fn line(&self, now: i64, room: usize) -> Option<String> {
        line(&self.newest(now), now, room)
    }
}

/// Where a reading ranks at `now`: dated by a clock since put back last, then by date.
fn rank(r: &Reading, now: i64) -> (bool, i64) {
    (r.at <= now.saturating_add(FUTURE), r.at)
}

/// Whether `a` is the later of two readings from the same second, as their windows tell: use only
/// grows within a window, so of two readings of the same window with the same reset, the one with
/// more used. Compared by the longest window they share; with none, or different resets (just
/// after a reset the lower percent is the fresh one), neither is.
fn ahead(a: &Reading, b: &Reading) -> bool {
    let shared = a.windows.iter().filter_map(|wa| {
        let wb = b.windows.iter().find(|wb| wb.minutes == wa.minutes)?;
        Some((wa, wb))
    });
    let Some((wa, wb)) = shared.max_by_key(|(wa, _)| wa.minutes) else { return false };
    wa.resets_at.is_some() && wa.resets_at == wb.resets_at && wa.used > wb.used
}

/// What a window is called by its length.
fn label(minutes: i64) -> String {
    match minutes {
        WEEK => "week".into(),
        m if m % 1440 == 0 => format!("{}d", m / 1440),
        m if m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{m}m"),
    }
}

/// A percent as the footer shows it: whole when it is, else to a tenth, rounded down, so it
/// never says 100 before the limit is reached. Under a tenth but above nothing is "<0.1", so 0
/// means nothing used.
fn percent(used: f64) -> String {
    // A hair up first, so a tenth that floating point puts just below itself isn't lost.
    let tenths = (used * 10.0 + 1e-6).floor();
    if tenths == 0.0 && used > 0.0 {
        "<0.1".into()
    } else if tenths % 10.0 == 0.0 {
        format!("{:.0}", tenths / 10.0)
    } else {
        format!("{:.1}", tenths / 10.0)
    }
}

/// "2d 4h", "3h 20m", "12m": `secs` from now, in its two largest units.
fn until(secs: i64) -> String {
    let mins = secs.max(0).saturating_add(59) / 60;
    let (d, h, m) = (mins / 1440, mins % 1440 / 60, mins % 60);
    match (d, h, m) {
        (0, 0, m) => format!("{}m", m.max(1)),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, 0, _) => format!("{d}d"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

fn line(readings: &[&Reading], now: i64, room: usize) -> Option<String> {
    let shown: Vec<(Cli, &Reading, Vec<&Window>)> = Cli::ALL
        .into_iter()
        .filter_map(|cli| {
            let r = readings.iter().copied().find(|r| r.cli() == Some(cli))?;
            let live: Vec<&Window> = r.windows.iter().filter(|w| w.live(r.at, now)).collect();
            (!live.is_empty()).then_some((cli, r, live))
        })
        .collect();
    if shown.is_empty() {
        return None;
    }
    // The CLI is named unless it's the only one and the default, as in the pane's header.
    let named = shown.len() > 1 || shown.iter().any(|(cli, ..)| !cli.is_default());
    let text = |long: bool| -> String {
        let parts: Vec<String> = shown
            .iter()
            .map(|(cli, r, windows)| {
                let windows: Vec<String> = windows
                    .iter()
                    .map(|w| {
                        let used = format!("{} {}%", label(w.minutes), percent(w.used));
                        match w.resets_at {
                            Some(at) if long => {
                                format!("{used} used, resets in {}", until(at.saturating_sub(now)))
                            }
                            _ if long => format!("{used} used"),
                            _ => used,
                        }
                    })
                    .collect();
                let name = if named { format!("{} ", cli.label()) } else { String::new() };
                // From a clock since put back: how old it is can't be told.
                let age = now.saturating_sub(r.at);
                let old = if r.at > now.saturating_add(FUTURE) {
                    " (age unknown)".to_string()
                } else if age > OLD {
                    format!(" ({})", util::ago_words(age))
                } else {
                    String::new()
                };
                format!("{name}{}{old}", windows.join(" · "))
            })
            .collect();
        parts.join(" · ")
    };
    [true, false].into_iter().map(text).find(|t| util::width(t) <= room)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;
    use proptest::prelude::*;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("tests/fixtures/limits/{name}")).unwrap()
    }

    fn week(used: f64, resets_in: i64) -> Window {
        Window { minutes: WEEK, resets_at: Some(NOW + resets_in), used }
    }

    fn claude(at: i64, windows: Vec<Window>) -> Reading {
        Reading { at, cli: "Claude".into(), windows, ..Reading::default() }
    }

    fn codex(at: i64, windows: Vec<Window>) -> Reading {
        Reading { at, cli: "Codex".into(), windows, ..Reading::default() }
    }

    /// The readings of sessions given as (status file's name, reading), set in that order.
    fn readings(set: &[(&str, &Reading)]) -> Readings {
        let mut all = Readings::default();
        for (session, r) in set {
            let path = format!("/state/status/acme/{session}.json");
            all.set(Path::new(&path), Some((*r).clone()), NOW);
        }
        all
    }

    /// When the fixtures were written: their resets are less than a week after.
    const WRITTEN: i64 = 1_795_780_000;

    #[test]
    fn reads_a_claude_status_line() {
        // As Claude Code 2.1.332 gave it on a plan with a weekly limit only.
        let r = parse_claude(&fixture("claude-week.json"), WRITTEN).unwrap();
        assert_eq!(
            r,
            Reading {
                api_ms: Some(3408),
                at: WRITTEN,
                cli: "Claude".into(),
                cost_usd: Some(0.01094117),
                held: vec![],
                tokens: None,
                windows: vec![Window { minutes: WEEK, resets_at: Some(1795971600), used: 25.0 }],
            }
        );
        assert_eq!(r.cli(), Some(Cli::Claude));
        // The docs' example: both windows, a fraction of a percent.
        let r = parse_claude(&fixture("claude-both.json"), 1738420000).unwrap();
        assert_eq!(
            r.windows,
            [
                Window { minutes: FIVE_HOURS, resets_at: Some(1738425600), used: 23.5 },
                Window { minutes: WEEK, resets_at: Some(1738857600), used: 41.2 },
            ]
        );
        // Before the first response, and with no subscription: no limits.
        assert_eq!(parse_claude(&fixture("claude-start.json"), WRITTEN), None);
    }

    #[test]
    fn a_claude_window_that_is_not_a_limit_is_left_out() {
        let limits = |v: Value| parse_claude(&json!({ "rate_limits": v }).to_string(), NOW);
        let week = |v: Value| limits(json!({ "seven_day": v })).map(|r| r.windows[0].clone());
        assert_eq!(
            week(json!({ "used_percentage": 7 })),
            Some(Window { minutes: WEEK, resets_at: None, used: 7.0 })
        );
        let in_a_week = NOW + 7 * 86400;
        assert_eq!(
            week(json!({ "used_percentage": 7, "resets_at": in_a_week + SLACK })),
            Some(Window { minutes: WEEK, resets_at: Some(in_a_week + SLACK), used: 7.0 })
        );
        for odd in [
            json!({ "used_percentage": "7" }),
            json!({ "used_percentage": -1 }),
            json!({ "used_percentage": 1e300 }),
            json!({ "resets_at": 5 }),
            // A reset that can't be one: further out than the window allows (in milliseconds,
            // say), before the epoch, or not a whole number of seconds.
            json!({ "used_percentage": 7, "resets_at": in_a_week + SLACK + 1 }),
            json!({ "used_percentage": 7, "resets_at": NOW * 1000 }),
            json!({ "used_percentage": 7, "resets_at": -5 }),
            json!({ "used_percentage": 7, "resets_at": "soon" }),
            json!({ "used_percentage": 7, "resets_at": 1.5e9 }),
            json!(null),
            json!(7),
        ] {
            assert_eq!(week(odd.clone()), None, "{odd}");
        }
        // The five hours' reset is at most five hours out.
        let five = |resets_at: i64| {
            limits(json!({ "five_hour": { "used_percentage": 7, "resets_at": resets_at } }))
        };
        assert!(five(NOW + 5 * 3600 + SLACK).is_some());
        assert_eq!(five(NOW + 5 * 3600 + SLACK + 1), None);
        // A gateway's spend limit counts dollars; an unknown window has no known length.
        assert_eq!(limits(json!({ "spend_limit": { "used_percentage": 50 } })), None);
        assert_eq!(limits(json!({ "seven_day_fast": { "used_percentage": 50 } })), None);
        assert_eq!(limits(json!(null)), None);
        assert_eq!(parse_claude("", NOW), None);
        assert_eq!(parse_claude("[1]", NOW), None);
    }

    #[test]
    fn reads_the_last_limits_of_a_codex_rollout() {
        // As Codex 0.171 wrote it on a plan with a weekly limit only: the first window is the week.
        let r = parse_codex(&fixture("codex-week.jsonl")).unwrap();
        assert_eq!(
            r,
            Reading {
                api_ms: None,
                at: util::parse_ts("2026-10-09T10:33:24.233Z").unwrap(),
                cli: "Codex".into(),
                cost_usd: None,
                held: vec![],
                tokens: Some(Tokens {
                    cached_input: 1280,
                    input: 1500,
                    output: 300,
                    reasoning_output: 120,
                    total: 1800,
                }),
                windows: vec![Window { minutes: WEEK, resets_at: Some(1792060000), used: 5.0 }],
            }
        );
        // As Codex 0.130 wrote it: five hours first, then the week; an older line is passed over.
        let r = parse_codex(&fixture("codex-both.jsonl")).unwrap();
        assert_eq!(
            r.windows,
            [
                Window { minutes: FIVE_HOURS, resets_at: Some(1778346000), used: 12.0 },
                Window { minutes: WEEK, resets_at: Some(1778900000), used: 40.0 },
            ]
        );
        // A session on an API key: the plan's line, with no window.
        assert_eq!(parse_codex(&fixture("codex-api-key.jsonl")), None);
    }

    fn token_count(at: &str, limits: &Value) -> String {
        json!({ "timestamp": at, "type": "event_msg",
            "payload": { "type": "token_count", "info": null, "rate_limits": limits } })
        .to_string()
    }

    /// The week, resetting a day after the lines' time.
    fn primary(used: f64, id: &Value) -> Value {
        json!({ "limit_id": id,
            "primary": { "used_percent": used, "window_minutes": 10080, "resets_at": 1791626400 },
            "secondary": null })
    }

    #[test]
    fn codex_lines_that_are_not_the_plans_are_passed_over() {
        let at = "2026-10-09T10:00:00.000Z";
        let later = "2026-10-09T10:05:00.000Z";
        let used = |tail: String| parse_codex(&tail).map(|r| r.windows[0].used);
        let plan = token_count(at, &primary(5.0, &json!("codex")));
        // Another limit's numbers, a line with none yet and a line cut short come after it.
        for after in [
            token_count(later, &primary(90.0, &json!("codex_other"))),
            token_count(later, &Value::Null),
            token_count(later, &primary(90.0, &json!(7))),
            r#"{"timestamp":"2026-10-09T10:05:00.000Z","type":"event_msg","payload":{"type":"token_count","#.into(),
            json!({ "timestamp": later, "type": "response_item",
                "payload": { "type": "message", "text": "token_count" } })
            .to_string(),
        ] {
            assert_eq!(used(format!("{plan}\n{after}\n")), Some(5.0), "{after}");
        }
        // Older files have no `limit_id`.
        let mut old = primary(6.0, &Value::Null);
        old.as_object_mut().unwrap().remove("limit_id");
        assert_eq!(used(token_count(at, &old)), Some(6.0));
        // The newest line of the plan's decides, even when it can't be read as a reading.
        let undated = token_count("soon", &primary(7.0, &json!("codex")));
        assert_eq!(used(format!("{plan}\n{undated}\n")), None);
        let no_length = json!({ "limit_id": "codex", "primary": { "used_percent": 7.0 } });
        assert_eq!(used(format!("{plan}\n{}\n", token_count(later, &no_length))), None);
        // A reset more than a week after the line is no reset time.
        let far = json!({ "limit_id": "codex", "primary": { "used_percent": 7.0,
            "window_minutes": 10080, "resets_at": 1791626400_i64 * 1000 } });
        assert_eq!(used(token_count(later, &far)), None);
        assert_eq!(parse_codex(""), None);
    }

    /// A folder of Codex's rollout files, and one outside it.
    fn rollouts(name: &str) -> (PathBuf, PathBuf) {
        let dir = store::scratch::dir().join(name);
        let (inside, outside) = (dir.join("codex/sessions"), dir.join("elsewhere"));
        std::fs::create_dir_all(inside.join("2026/10/09")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        (inside, outside)
    }

    #[test]
    fn reads_the_end_of_a_file_from_a_whole_line() {
        let (folder, _) = rollouts("limits-tail");
        let path = folder.join("2026/10/09/rollout.jsonl");
        std::fs::write(&path, "one\ntwo\n").unwrap();
        assert_eq!(tail(&path, &folder, TAIL).as_deref(), Some("one\ntwo\n"));
        assert_eq!(tail(&path, &folder, 4).as_deref(), Some(""));
        assert_eq!(tail(&path, &folder, 5).as_deref(), Some("two\n"));
        // Longer than is read: the line the read starts inside is dropped.
        let long = "x".repeat(usize::try_from(TAIL).unwrap());
        std::fs::write(&path, format!("{long}\nlast\n")).unwrap();
        assert_eq!(tail(&path, &folder, TAIL).as_deref(), Some("last\n"));
        std::fs::write(&path, format!("{long}{long}")).unwrap();
        assert_eq!(tail(&path, &folder, TAIL).as_deref(), Some(""));
        assert_eq!(tail(&folder.join("missing"), &folder, TAIL), None);
    }

    #[test]
    fn only_a_plain_file_in_the_clis_own_folder_is_read() {
        let (folder, outside) = rollouts("limits-where");
        let elsewhere = outside.join("rollout.jsonl");
        std::fs::write(&elsewhere, "one\n").unwrap();
        // Outside it, by its own path or by one through the folder.
        assert_eq!(tail(&elsewhere, &folder, TAIL), None);
        assert_eq!(tail(&folder.join("../../elsewhere/rollout.jsonl"), &folder, TAIL), None);
        // A link inside it to a file outside, and one to a device that never ends.
        let link = folder.join("2026/10/09/rollout-link.jsonl");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        assert_eq!(tail(&link, &folder, TAIL), None);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &link).unwrap();
        assert_eq!(tail(&link, &folder, TAIL), None);
        // A named pipe inside it, which is never waited on, and a folder.
        let pipe = folder.join("2026/10/09/rollout-pipe.jsonl");
        let c = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: `c` is a path as a C string that lives through the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(tail(&pipe, &folder, TAIL), None);
        assert_eq!(tail(&folder.join("2026"), &folder, TAIL), None);
        // The folder itself may be a link, as a linked home is.
        let linked = outside.join("sessions-link");
        std::os::unix::fs::symlink(&folder, &linked).unwrap();
        let path = folder.join("2026/10/09/rollout.jsonl");
        std::fs::write(&path, "one\n").unwrap();
        assert_eq!(tail(&path, &linked, TAIL).as_deref(), Some("one\n"));
        assert_eq!(
            tail(&linked.join("2026/10/09/rollout.jsonl"), &folder, TAIL).as_deref(),
            Some("one\n")
        );
    }

    #[test]
    fn saves_a_reading_whole_and_keeps_the_time_of_one_repeated() {
        let status = store::scratch::dir().join("limits-save/acme/ENG-52.json");
        let reading = |at: i64, api_ms: u64, used: f64| Reading {
            api_ms: Some(api_ms),
            cost_usd: Some(0.25),
            ..claude(at, vec![week(used, 3600)])
        };
        save(&status, reading(NOW, 100, 24.0)).unwrap();
        let path = file(&status);
        assert!(path.ends_with("ENG-52.limits"));
        assert_eq!(read(&path), Some(reading(NOW, 100, 24.0)));
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp file");
        // A timer runs the status line again five minutes on, with nothing new from the API.
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();
        save(&status, reading(NOW + 300, 100, 24.0)).unwrap();
        assert_eq!(read(&path).unwrap().at, NOW);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), written, "not rewritten");
        // A response since: confirmed now, whether or not the percent moved.
        save(&status, reading(NOW + 600, 250, 24.0)).unwrap();
        assert_eq!(read(&path).unwrap().at, NOW + 600);
        // A percent that moved is news, though the API time didn't.
        save(&status, reading(NOW + 900, 250, 25.0)).unwrap();
        assert_eq!(read(&path), Some(reading(NOW + 900, 250, 25.0)));
        // Codex's reading has its line's time, which stands.
        save(&status, codex(NOW - 50, vec![week(5.0, 3600)])).unwrap();
        assert_eq!(read(&path), Some(codex(NOW - 50, vec![week(5.0, 3600)])));
    }

    #[test]
    fn a_window_that_resets_gives_an_old_reading_no_new_time() {
        let status = store::scratch::dir().join("limits-reset/acme/ENG-52.json");
        let five = Window { minutes: FIVE_HOURS, resets_at: Some(NOW + 3600), used: 40.0 };
        let both =
            Reading { api_ms: Some(100), ..claude(NOW, vec![five.clone(), week(24.0, 86400)]) };
        save(&status, both).unwrap();
        // An hour on, the five hours reset and Claude Code runs the status line again with the
        // week alone: no response since, so the reading is as old as it was.
        let after = Reading { api_ms: Some(100), ..claude(NOW + 3600, vec![week(24.0, 86400)]) };
        save(&status, after).unwrap();
        let saved = read(&file(&status)).unwrap();
        assert_eq!((saved.at, saved.windows.len()), (NOW, 1));
        // So another session's newer reading of the week still stands over it.
        let other = claude(NOW + 60, vec![week(25.0, 86400)]);
        let all = readings(&[("ENG-53", &other), ("ENG-52", &saved)]);
        assert_eq!(all.line(NOW + 3600, 200).unwrap(), "week 25% used, resets in 23h (59m ago)");
        // The five hours coming back, with the same numbers and no response since, is no news.
        let back = Reading {
            api_ms: Some(100),
            ..claude(NOW + 3700, vec![five.clone(), week(24.0, 86400)])
        };
        save(&status, back).unwrap();
        let saved = read(&file(&status)).unwrap();
        assert_eq!((saved.at, saved.windows.len(), saved.held.len()), (NOW, 2, 0));
    }

    #[test]
    fn the_record_holds_numbers_and_the_clis_name_only() {
        let r = parse_claude(&fixture("claude-week.json"), WRITTEN).unwrap();
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"api_ms":3408,"at":1795780000,"cli":"Claude","cost_usd":0.01094117,"windows":[{"minutes":10080,"resets_at":1795971600,"used":25.0}]}"#
        );
        let r = parse_codex(&fixture("codex-week.jsonl")).unwrap();
        let text = serde_json::to_string(&r).unwrap();
        assert_eq!(
            text,
            r#"{"at":1791542004,"cli":"Codex","tokens":{"cached_input":1280,"input":1500,"output":300,"reasoning_output":120,"total":1800},"windows":[{"minutes":10080,"resets_at":1792060000,"used":5.0}]}"#
        );
        // Nothing of what was said, and no path: every value is a number but the CLI's name.
        fn strings(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::String(s) => out.push(s.clone()),
                Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
                Value::Object(o) => o.values().for_each(|v| strings(v, out)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        strings(&serde_json::from_str(&text).unwrap(), &mut found);
        assert_eq!(found, ["Codex"]);
    }

    #[test]
    fn reads_records_other_releases_wrote() {
        // A newer release's fields, and odd values, which read as none.
        let r = parse_record(
            r#"{"at":"soon","cli":"Claude","plan":"max","cost_usd":"lots","windows":[{"minutes":10080,"used":25,"label":"week"}]}"#,
        )
        .unwrap();
        assert_eq!(r, claude(0, vec![Window { minutes: WEEK, resets_at: None, used: 25.0 }]));
        // Windows that can't be limits are dropped; with none left there's no reading.
        let r = parse_record(&format!(
            r#"{{"at":{NOW},"cli":"Codex","windows":[{{"minutes":10080,"used":5}},{{"minutes":0,"used":5}},{{"minutes":300,"used":-2}},{{"minutes":300,"used":5,"resets_at":{}}}]}}"#,
            NOW * 1000
        ))
        .unwrap();
        assert_eq!(r.windows, [Window { minutes: WEEK, resets_at: None, used: 5.0 }]);
        // So are windows held that can't be, which would otherwise make a window's return no news.
        let r = parse_record(&format!(
            r#"{{"at":{NOW},"cli":"Claude","windows":[{{"minutes":10080,"used":5}}],"held":[{{"minutes":300,"used":5,"resets_at":{}}},{{"minutes":300,"used":7}}]}}"#,
            NOW * 1000
        ))
        .unwrap();
        assert_eq!(r.held, [Window { minutes: FIVE_HOURS, resets_at: None, used: 7.0 }]);
        for none in [r#"{"cli":"Claude","windows":[]}"#, r#"{"windows":7}"#, "[1]", "{", ""] {
            assert_eq!(parse_record(none), None, "{none}");
        }
        // A window as long as no window is, a time long before the epoch, a reset as late as
        // can be: read and shown, or not, without the arithmetic overflowing (found by
        // `any_record_reads_and_its_line_fits`).
        let huge = |at: i64, resets: &str| {
            let w = format!(r#"{{"minutes":153722867280912931,"used":5{resets}}}"#);
            parse_record(&format!(r#"{{"at":{at},"cli":"Claude","windows":[{w}]}}"#))
        };
        let far = format!(r#","resets_at":{}"#, i64::MAX);
        assert_eq!(huge(i64::MIN, &far), None, "a reset no window that old reaches");
        for (at, resets) in [(i64::MIN, ""), (0, ""), (0, far.as_str()), (i64::MAX, far.as_str())] {
            let r = huge(at, resets).unwrap();
            let all = readings(&[("ENG-52", &r)]);
            all.line(0, 200);
            all.line(i64::MAX, 200);
            all.line(i64::MIN, 200);
        }
        // A CLI this release doesn't know has no line.
        let other = Reading { cli: "Other".into(), ..claude(NOW, vec![week(5.0, 60)]) };
        assert_eq!(readings(&[("ENG-52", &other)]).line(NOW, 200), None);
    }

    #[test]
    fn the_newest_reading_of_each_cli_stands() {
        let mut all = Readings::default();
        assert_eq!(all.line(NOW, 200), None);
        let session = |key: &str| PathBuf::from(format!("/state/status/acme/{key}.json"));
        let set = |all: &mut Readings, key: &str, r: Reading| all.set(&session(key), Some(r), NOW);
        assert!(set(&mut all, "ENG-52", claude(NOW - 60, vec![week(24.0, 7200)])));
        // Another session's older reading doesn't show; nor is the same one set again a change.
        assert!(set(&mut all, "ENG-53", claude(NOW - 600, vec![week(23.0, 7200)])));
        assert!(!set(&mut all, "ENG-52", claude(NOW - 60, vec![week(24.0, 7200)])));
        assert_eq!(all.line(NOW, 200).unwrap(), "week 24% used, resets in 2h");
        assert!(set(&mut all, "ENG-70", claude(NOW, vec![week(25.0, 7200)])));
        assert_eq!(all.line(NOW, 200).unwrap(), "week 25% used, resets in 2h");
        // Codex's is its own account's.
        assert!(set(&mut all, "ENG-61", codex(NOW - 30, vec![week(5.0, 90000)])));
        assert_eq!(
            all.line(NOW, 200).unwrap(),
            "Claude week 25% used, resets in 2h · Codex week 5% used, resets in 1d 1h"
        );
    }

    #[test]
    fn a_reading_whose_session_goes_still_counts() {
        let session = |key: &str| PathBuf::from(format!("/state/status/acme/{key}.json"));
        // ENG-52 read 80% 30 s ago, ENG-53 60% 40 minutes ago; ENG-52's ticket is closed.
        let mut all = readings(&[
            ("ENG-52", &claude(NOW - 30, vec![week(80.0, 86400)])),
            ("ENG-53", &claude(NOW - 2400, vec![week(60.0, 86400)])),
        ]);
        assert!(all.retain(|s| s != session("ENG-52"), NOW));
        assert!(!all.retain(|s| s != session("ENG-52"), NOW));
        // The line stays at 80%, the best fact about the account, and says how old it is.
        assert_eq!(all.line(NOW + 900, 200).unwrap(), "week 80% used, resets in 23h 45m (15m ago)");
        // A newer reading from a session still there shows over it.
        all.set(&session("ENG-53"), Some(claude(NOW + 60, vec![week(81.0, 86400)])), NOW);
        assert_eq!(all.line(NOW + 60, 200).unwrap(), "week 81% used, resets in 23h 59m");
        // The only reading's ticket closed, or its record gone: the line stays.
        let mut one = readings(&[("ENG-52", &claude(NOW - 30, vec![week(80.0, 86400)]))]);
        assert!(one.set(&session("ENG-52"), None, NOW));
        assert!(!one.set(&session("ENG-52"), None, NOW));
        assert_eq!(one.line(NOW, 200).unwrap(), "week 80% used, resets in 1d");
        // Until its window resets.
        assert_eq!(one.line(NOW + 86400, 200), None);
        // Of two gone, the newer is kept, in either order.
        for order in [[0, 1], [1, 0]] {
            let pair = [
                ("ENG-52", claude(NOW - 30, vec![week(80.0, 86400)])),
                ("ENG-53", claude(NOW - 2400, vec![week(60.0, 86400)])),
            ];
            let mut all = readings(&order.map(|i| (pair[i].0, &pair[i].1)));
            all.retain(|_| false, NOW);
            assert_eq!(all.line(NOW, 200).unwrap(), "week 80% used, resets in 1d");
        }
        // One gone whose windows have reset doesn't stand in for a session's that hasn't.
        let mut all = readings(&[
            (
                "ENG-52",
                &claude(
                    NOW - 30,
                    vec![Window { minutes: FIVE_HOURS, resets_at: Some(NOW + 60), used: 90.0 }],
                ),
            ),
            ("ENG-53", &claude(NOW - 2400, vec![week(60.0, 86400)])),
        ]);
        all.retain(|s| s != session("ENG-52"), NOW);
        assert_eq!(all.line(NOW + 120, 200).unwrap(), "week 60% used, resets in 23h 58m (42m ago)");
    }

    #[test]
    fn the_same_readings_give_the_same_line_in_any_order() {
        let orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        let five = |used: f64, resets_in: i64| Window {
            minutes: FIVE_HOURS,
            resets_at: Some(NOW + resets_in),
            used,
        };
        let sets = [
            // One from a clock that was ahead, one a day old, one a minute old.
            (
                [
                    ("ENG-52", claude(NOW + 7200, vec![week(30.0, 86400)])),
                    ("ENG-53", claude(NOW - 86400, vec![week(10.0, 186_400)])),
                    ("ENG-70", claude(NOW - 60, vec![week(25.0, 86400)])),
                ],
                "week 25% used, resets in 1d",
            ),
            // Two from the same second with the same reset: more used is the later.
            (
                [
                    ("ENG-52", claude(NOW - 60, vec![week(26.0, 86400)])),
                    ("ENG-53", claude(NOW - 60, vec![week(25.0, 86400)])),
                    ("ENG-70", claude(NOW - 600, vec![week(24.0, 86400)])),
                ],
                "week 26% used, resets in 1d",
            ),
            // Compared by the longest window they share, not each one's first.
            (
                [
                    ("ENG-52", claude(NOW - 60, vec![five(40.0, 3600), week(20.0, 86400)])),
                    ("ENG-53", claude(NOW - 60, vec![five(50.0, 3600), week(10.0, 86400)])),
                    ("ENG-70", claude(NOW - 600, vec![week(24.0, 86400)])),
                ],
                "5h 40% used, resets in 1h · week 20% used, resets in 1d",
            ),
            // Different resets, as just after one: the percents say nothing, so the file.
            (
                [
                    ("ENG-52", claude(NOW - 60, vec![week(90.0, 86400)])),
                    ("ENG-53", claude(NOW - 60, vec![week(1.0, 86400 * 7)])),
                    ("ENG-70", claude(NOW - 600, vec![week(24.0, 86400)])),
                ],
                "week 1% used, resets in 7d",
            ),
            // No window in common: the file.
            (
                [
                    ("ENG-53", claude(NOW - 60, vec![week(20.0, 86400)])),
                    ("ENG-52", claude(NOW - 60, vec![five(70.0, 3600)])),
                    ("ENG-70", claude(NOW - 600, vec![week(24.0, 86400)])),
                ],
                "week 20% used, resets in 1d",
            ),
        ];
        for (set, expected) in &sets {
            for order in &orders {
                let set: Vec<(&str, &Reading)> =
                    order.iter().map(|&i| (set[i].0, &set[i].1)).collect();
                assert_eq!(readings(&set).line(NOW, 200).unwrap(), *expected, "{order:?}");
            }
        }
    }

    #[test]
    fn a_clock_put_back_doesnt_hold_the_line() {
        // Session A reads H, then the clock steps back ten seconds, and session B's record is
        // rewritten with an hour-old reading (its five hours reset, no response since).
        let h = claude(NOW, vec![week(25.0, 86400)]);
        let o = claude(NOW - 3600, vec![week(24.0, 86400)]);
        let all = readings(&[("ENG-52", &h), ("ENG-53", &o)]);
        // While the clock is behind, H looks to be from the future and doesn't show...
        assert_eq!(all.line(NOW - 10, 200).unwrap(), "week 24% used, resets in 1d (59m ago)");
        // ...a few seconds is the same clock read a moment apart...
        assert_eq!(all.line(NOW - FUTURE, 200).unwrap(), "week 25% used, resets in 1d");
        // ...and once the clock catches up it's H again, without its file being read again.
        assert_eq!(all.line(NOW, 200).unwrap(), "week 25% used, resets in 1d");
        // Read while the clock was 40 minutes ahead, then the clock is put right: its age can't
        // be told, so it doesn't pass as fresh, and any reading from now shows over it.
        let ahead = claude(NOW + 2400, vec![week(24.0, 86400)]);
        let all = readings(&[("ENG-52", &ahead)]);
        assert_eq!(all.line(NOW, 200).unwrap(), "week 24% used, resets in 1d (age unknown)");
        assert_eq!(all.line(NOW, 22).unwrap(), "week 24% (age unknown)");
        let now = claude(NOW, vec![week(25.0, 86400)]);
        let all = readings(&[("ENG-52", &ahead), ("ENG-53", &now)]);
        assert_eq!(all.line(NOW, 200).unwrap(), "week 25% used, resets in 1d");
        // Of two from the future, the later; and once the clock reaches it, it's a real one.
        let further = claude(NOW + 3000, vec![week(23.0, 86400)]);
        for set in
            [[("ENG-52", &further), ("ENG-53", &ahead)], [("ENG-53", &ahead), ("ENG-52", &further)]]
        {
            let all = readings(&set);
            assert_eq!(all.line(NOW, 200).unwrap(), "week 23% used, resets in 1d (age unknown)");
            // Once the clock passes the earlier one's date it counts as real, and ranks first.
            assert_eq!(all.line(NOW + 2400, 200).unwrap(), "week 24% used, resets in 23h 20m");
            assert_eq!(all.line(NOW + 3000, 200).unwrap(), "week 23% used, resets in 23h 10m");
        }
    }

    #[test]
    fn only_a_reading_that_says_nothing_new_keeps_its_time() {
        let status = store::scratch::dir().join("limits-news/acme/ENG-52.json");
        let saved = || read(&file(&status)).unwrap();
        let five = Window { minutes: FIVE_HOURS, resets_at: Some(NOW + 3600), used: 40.0 };
        // No API time at all: the same numbers keep the time they were first seen.
        let none = |at: i64, windows: Vec<Window>| claude(at, windows);
        save(&status, none(NOW, vec![five.clone(), week(24.0, 86400)])).unwrap();
        save(&status, none(NOW + 30, vec![five.clone(), week(24.0, 86400)])).unwrap();
        assert_eq!(saved().at, NOW);
        // A window gone is no news; a percent changed is.
        save(&status, none(NOW + 60, vec![week(24.0, 86400)])).unwrap();
        assert_eq!(saved().at, NOW);
        save(&status, none(NOW + 90, vec![week(25.0, 86400)])).unwrap();
        assert_eq!(saved().at, NOW + 90);
        // So is a window that wasn't there, and a reset that moved.
        save(&status, none(NOW + 120, vec![five.clone(), week(25.0, 86400)])).unwrap();
        assert_eq!(saved().at, NOW + 120);
        let moved = Window { resets_at: Some(NOW + 7200), ..five };
        save(&status, none(NOW + 150, vec![moved, week(25.0, 86400)])).unwrap();
        assert_eq!(saved().at, NOW + 150);
        // A Claude reading over a Codex one with the same numbers and no API time is news.
        save(&status, codex(NOW + 170, vec![week(25.0, 86400)])).unwrap();
        save(&status, none(NOW + 180, vec![week(25.0, 86400)])).unwrap();
        assert_eq!(saved().at, NOW + 180);
        // A Codex line's time stands, whatever it says.
        save(&status, codex(NOW + 200, vec![week(5.0, 86400)])).unwrap();
        save(&status, codex(NOW + 260, vec![week(5.0, 86400)])).unwrap();
        assert_eq!(saved().at, NOW + 260);
    }

    #[test]
    fn the_line_says_each_window_its_reset_and_its_age() {
        let five =
            Window { minutes: FIVE_HOURS, resets_at: Some(NOW + 3 * 3600 + 20 * 60), used: 40.4 };
        let both = [claude(NOW, vec![five.clone(), week(25.0, 2 * 86400 + 4 * 3600)])];
        assert_eq!(
            line(&both.iter().collect::<Vec<_>>(), NOW, 200).unwrap(),
            "5h 40.4% used, resets in 3h 20m · week 25% used, resets in 2d 4h"
        );
        // Short of room, the percents alone; shorter still, nothing.
        assert_eq!(line(&both.iter().collect::<Vec<_>>(), NOW, 63).unwrap(), "5h 40.4% · week 25%");
        assert_eq!(line(&both.iter().collect::<Vec<_>>(), NOW, 19).unwrap(), "5h 40.4% · week 25%");
        assert_eq!(line(&both.iter().collect::<Vec<_>>(), NOW, 18), None);
        // A window past its reset is left out: its percent is the last window's.
        assert_eq!(
            line(&both.iter().collect::<Vec<_>>(), NOW + 4 * 3600, 200).unwrap(),
            "week 25% used, resets in 2d (4h ago)"
        );
        assert_eq!(line(&both.iter().collect::<Vec<_>>(), NOW + 3 * 86400, 200), None);
        // At the very second it resets, too.
        let at_reset = NOW + 3 * 3600 + 20 * 60;
        assert_eq!(
            line(&both.iter().collect::<Vec<_>>(), at_reset, 200).unwrap(),
            "week 25% used, resets in 2d (3h ago)"
        );
        // Old once it's over a quarter of an hour since a response brought it.
        let one = [claude(NOW, vec![week(25.0, 86400)])];
        assert_eq!(
            line(&one.iter().collect::<Vec<_>>(), NOW + 900, 200).unwrap(),
            "week 25% used, resets in 23h 45m"
        );
        assert_eq!(
            line(&one.iter().collect::<Vec<_>>(), NOW + 901, 200).unwrap(),
            "week 25% used, resets in 23h 45m (15m ago)"
        );
        assert_eq!(
            line(&one.iter().collect::<Vec<_>>(), NOW + 901, 20).unwrap(),
            "week 25% (15m ago)"
        );
        // No reset time, other lengths, and more than all of it.
        let odd = [codex(
            NOW,
            vec![
                Window { minutes: 90, resets_at: None, used: 104.0 },
                Window { minutes: 1440, resets_at: Some(NOW + 30), used: 0.04 },
                Window { minutes: 43200, resets_at: Some(NOW + 61), used: 99.96 },
            ],
        )];
        assert_eq!(
            line(&odd.iter().collect::<Vec<_>>(), NOW, 200).unwrap(),
            "Codex 90m 104% used · 1d <0.1% used, resets in 1m · 30d 99.9% used, resets in 2m"
        );
        // A window with no reset time says nothing once it's older than the window.
        assert_eq!(
            line(&odd.iter().collect::<Vec<_>>(), NOW + 90 * 60 - 1, 200).unwrap(),
            "Codex 90m 104% used (1h ago)"
        );
        assert_eq!(line(&odd.iter().collect::<Vec<_>>(), NOW + 90 * 60, 200), None);
        let tiny = [codex(NOW - 1000, vec![week(0.04, 86400)])];
        assert_eq!(
            line(&tiny.iter().collect::<Vec<_>>(), NOW, 26).unwrap(),
            "Codex week <0.1% (16m ago)"
        );
        assert_eq!(label(600), "10h");
        assert_eq!(
            (until(3600), until(86400), until(90061)),
            ("1h".into(), "1d".into(), "1d 1h".into())
        );
        let shown: Vec<String> = [0.0, 0.04, 0.4, 23.5, 41.2, 99.6, 99.96, 100.0, 104.0]
            .into_iter()
            .map(percent)
            .collect();
        assert_eq!(shown, ["0", "<0.1", "0.4", "23.5", "41.2", "99.6", "99.9", "100", "104"]);
    }

    /// A Claude window as a status line's input might hold it, and the window it must give, or
    /// none: each kind decided here, not by the code under test.
    fn claude_window(minutes: i64) -> impl Strategy<Value = (Value, Option<Window>)> {
        let most = NOW + minutes * 60 + SLACK;
        prop_oneof![
            // Whole or not, with a reset in reach or none.
            (0u32..=1000, prop::option::of(NOW..=most)).prop_map(move |(tenths, resets_at)| {
                let used = f64::from(tenths) / 10.0;
                let w = Window { minutes, resets_at, used };
                let mut v = json!({ "used_percentage": used });
                if let Some(r) = resets_at {
                    v["resets_at"] = json!(r);
                }
                (v, Some(w))
            }),
            // A reset out of reach.
            (most + 1..most * 1000)
                .prop_map(|r| (json!({ "used_percentage": 5, "resets_at": r }), None)),
            // A percent that isn't one.
            prop_oneof![
                Just(json!(-0.5)),
                Just(json!(1000.5)),
                Just(json!("5")),
                Just(json!(null)),
                Just(json!([5])),
            ]
            .prop_map(|u| (json!({ "used_percentage": u }), None)),
            // Not a window.
            prop_oneof![Just(json!(5)), Just(json!("week")), Just(json!(null)), Just(json!({}))]
                .prop_map(|v| (v, None)),
        ]
    }

    /// A rollout line, and what it is to the parser, decided here: the plan's limits (with the
    /// percent it must give, or none when no window can be read), another's, or not one.
    #[derive(Clone, Debug)]
    enum Kind {
        Plan(Option<f64>),
        Other,
    }

    fn rollout_line() -> impl Strategy<Value = (String, Kind)> {
        let at = "2026-10-09T10:00:00.000Z";
        let resets: i64 = 1_791_626_400; // a day after `at`
        let line = move |kind: &str, payload: Value| {
            json!({ "timestamp": at, "type": kind, "payload": payload }).to_string()
        };
        prop_oneof![
            // The plan's, with a window that is one.
            (0u32..=1000, prop_oneof![Just(json!("codex")), Just(Value::Null)]).prop_map(
                move |(tenths, id)| {
                    let used = f64::from(tenths) / 10.0;
                    let limits = json!({ "limit_id": id, "primary": { "used_percent": used,
                        "window_minutes": 10080, "resets_at": resets }, "secondary": null });
                    let payload = json!({ "type": "token_count", "rate_limits": limits });
                    (line("event_msg", payload), Kind::Plan(Some(used)))
                }
            ),
            // The plan's, with no window to read: an API key's, or a reset out of reach.
            prop_oneof![
                Just(json!({ "limit_id": "codex", "primary": null, "secondary": null })),
                Just(json!({ "limit_id": "codex", "primary": { "used_percent": 5,
                    "window_minutes": 10080, "resets_at": resets * 1000 } })),
            ]
            .prop_map(move |limits| {
                let payload = json!({ "type": "token_count", "rate_limits": limits });
                (line("event_msg", payload), Kind::Plan(None))
            }),
            // Another limit's, a line with none yet, and lines that aren't the event.
            Just(line(
                "event_msg",
                json!({ "type": "token_count", "rate_limits": { "limit_id": "codex_other",
                "primary": { "used_percent": 50, "window_minutes": 10080 } } })
            ))
            .prop_map(|l| (l, Kind::Other)),
            Just(line("event_msg", json!({ "type": "token_count", "rate_limits": null })))
                .prop_map(|l| (l, Kind::Other)),
            "\\PC{0,20}".prop_map(move |text| {
                (line("response_item", json!({ "type": "message", "text": text })), Kind::Other)
            }),
            Just(r#"{"type":"event_msg","payload":{"type":"token_count""#.to_string())
                .prop_map(|l| (l, Kind::Other)),
        ]
    }

    /// What every reading must be, whatever it was read from.
    fn sound(r: &Reading) -> Result<(), TestCaseError> {
        prop_assert!(!r.windows.is_empty());
        prop_assert!(r.cli().is_some());
        for w in &r.windows {
            prop_assert!(w.plausible(r.at), "{w:?}");
        }
        prop_assert!(r.windows.is_sorted_by_key(|w| w.minutes));
        Ok(())
    }

    fn value() -> impl Strategy<Value = Value> {
        prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            any::<f64>().prop_map(Value::from),
            (0.0..150.0f64).prop_map(Value::from),
            (0..2_000_000_000i64).prop_map(Value::from),
            "\\PC{0,8}".prop_map(Value::from),
            Just(json!([1, "a"])),
        ]
    }

    fn object(keys: &'static [&'static str]) -> impl Strategy<Value = Value> {
        prop::collection::btree_map(prop::sample::select(keys), value(), 0..keys.len())
            .prop_map(|m| Value::Object(m.into_iter().map(|(k, v)| (k.to_string(), v)).collect()))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn both_parsers_and_the_record_take_any_text(s in "\\PC{0,80}") {
            prop_assert_eq!(parse_claude(&s, NOW), None);
            parse_codex(&s);
            parse_record(&s);
        }

        /// Whatever the status line's input holds, the reading has exactly the windows it should.
        #[test]
        fn a_claude_reading_is_what_the_input_says(
            five in prop::option::of(claude_window(FIVE_HOURS)),
            week in prop::option::of(claude_window(WEEK)),
            cost in value(),
        ) {
            let mut limits = serde_json::Map::new();
            let mut expected = Vec::new();
            for (name, w) in [("five_hour", &five), ("seven_day", &week)] {
                if let Some((v, window)) = w {
                    limits.insert(name.into(), v.clone());
                    expected.extend(window.clone());
                }
            }
            let input = json!({ "rate_limits": limits, "cost": cost, "cwd": "/src/acme" });
            match parse_claude(&input.to_string(), NOW) {
                Some(r) => {
                    sound(&r)?;
                    prop_assert_eq!(&r.windows, &expected);
                    prop_assert_eq!(r.at, NOW);
                    prop_assert_eq!(parse_record(&serde_json::to_string(&r).unwrap()), Some(r));
                }
                None => prop_assert!(expected.is_empty()),
            }
        }

        /// Whatever a rollout's lines hold, the reading is the last line of the plan's limits,
        /// or none when that line has no window to read.
        #[test]
        fn a_codex_reading_is_the_last_of_the_plans_lines(
            lines in prop::collection::vec(rollout_line(), 0..6),
        ) {
            let tail: String = lines.iter().map(|(l, _)| format!("{l}\n")).collect();
            let expected = lines.iter().rev().find_map(|(_, kind)| match kind {
                Kind::Plan(used) => Some(*used),
                Kind::Other => None,
            });
            let got = parse_codex(&tail);
            prop_assert_eq!(got.as_ref().map(|r| r.windows[0].used), expected.flatten());
            if let Some(r) = got {
                sound(&r)?;
                prop_assert_eq!(parse_record(&serde_json::to_string(&r).unwrap()), Some(r.clone()));
                prop_assert!(line(&[&r], 1791540000, 400).is_some_and(|l| l.starts_with("Codex ")));
            }
        }

        /// A record is other processes' text too: any object reads, and what it shows fits.
        #[test]
        fn any_record_reads_and_its_line_fits(
            fields in object(&["api_ms", "at", "cli", "cost_usd", "tokens", "windows", "plan"]),
            windows in prop::collection::vec(object(&["minutes", "resets_at", "used"]), 0..4),
            cli in prop::sample::select(vec!["Claude", "Codex", "Other"]),
            room in 0..120usize,
            now in 0..2_000_000_000i64,
        ) {
            let mut v = fields;
            if v.get("windows").is_none() {
                v["windows"] = Value::Array(windows);
            }
            if v.get("cli").is_none() {
                v["cli"] = json!(cli);
            }
            if let Some(r) = parse_record(&v.to_string()) {
                if r.cli().is_some() {
                    sound(&r)?;
                }
                if let Some(l) = readings(&[("ENG-52", &r)]).line(now, room) {
                    prop_assert!(util::width(&l) <= room, "{l}");
                }
            }
        }
    }
}
