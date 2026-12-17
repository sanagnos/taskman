//! The subscription's usage limits as the coding CLIs report them: how much of each window (five
//! hours, a week) the account has used, and when the window resets.
//!
//! Neither CLI has a command that prints them. Claude Code passes them to a status line command, so
//! its sessions start with one that saves them (`statusline`); Codex writes them with its token
//! counts into the session's rollout file, whose end its hooks read (`hook::run`). Both leave one
//! record beside the session's status file; the TUI's poll merges each reading it reads, window by
//! window, into one fact per window for each CLI, which the footer shows (`App::poll_status`,
//! `Facts`). See "Usage limits" in docs/design.md.
//!
//! Both parsers read text another program wrote: anything odd or missing gives no reading, never
//! a wrong one. The record holds numbers and the CLI's name only: no prompt, message or path.

use crate::spend::Estimate;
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
pub(crate) const FUTURE: i64 = 5;

/// How long a reading of the week with no reset time counts toward the limit the user set
/// (`Facts::week_held`). The footer goes on showing it for as long as the week it could be of,
/// but sessions held on it would be held past the week's real end, which taskman can't know, and
/// with every session stopped no newer reading comes to say so.
const BARE_HOLDS: i64 = 3600;

/// How much of a rollout file's end is read for its last limits at first. A line with them
/// follows every model response, so they're near the end, unless a tool's output is long.
const TAIL_FIRST: u64 = 64 << 10;

/// The most of a rollout file's end that's read for them.
const TAIL: u64 = 1 << 20;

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
    pub(crate) fn plausible(&self, at: i64) -> bool {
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
/// or hold something else. One has gone, which nothing ever read: `cost_usd`, what a Claude
/// session had cost. That's counted in the session's spend record now (`spend`), by the start of
/// the session it's of; a record that still has the key reads as before.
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
    (!windows.is_empty()).then(|| Reading {
        api_ms: v["cost"]["total_api_duration_ms"].as_u64(),
        at: now,
        cli: Cli::Claude.label().into(),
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
fn tail(path: &Path, folder: &Path, most: u64) -> Option<String> {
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

/// The limits at the end of `transcript`, a file `cli` writes them into, read now: only the limits
/// and the token totals of its last `token_count` line (`parse_codex`), never what was said, and
/// only from a regular file inside `folder`, the CLI's own (`Cli::limits_folder`: Codex's
/// sessions), a little of its end first (`tail`). The one place such a file is opened: by a hook,
/// whose input names it, and by the TUI as it resumes a session (`Cli::transcript`).
pub fn last_in(cli: Cli, folder: &Path, transcript: &Path) -> Option<Reading> {
    let last = [TAIL_FIRST, TAIL]
        .into_iter()
        .filter_map(|most| tail(transcript, folder, most))
        .find(|tail| tail.contains("token_count"))?;
    cli.limits(&last, util::now())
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
/// API time says. A Codex reading has the time of its line, which stands, and one older than the
/// saved reading of the same CLI keeps that one, the clock reading `now`: it's from further back
/// in the session's file, read as the session resumed, saved after a turn's hook had saved a newer
/// one. Unless the saved one is dated after now (`FUTURE`): that's from a clock since put back,
/// and keeping it would hold the session's reading still until the clock caught up.
fn confirmed(prev: Option<&Reading>, mut new: Reading, now: i64) -> Reading {
    let Some(prev) = prev else { return new };
    if new.cli().is_some_and(|c| !c.limits_dated_when_read())
        && prev.cli == new.cli
        && new.at < prev.at
        && prev.at <= now.saturating_add(FUTURE)
    {
        return prev.clone();
    }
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
    let reading = confirmed(prev.as_ref(), reading, util::now());
    if prev.as_ref() == Some(&reading) {
        return Ok(());
    }
    write_whole(&path, &serde_json::to_string(&reading)?)
}

/// How far apart, in seconds, the resets one window gives can be and still be the same period.
/// Within a period they were seen to wobble by at most 36 s (Codex; Claude Code's fall on the
/// hour); different periods' resets were days apart, the closest about 3 days. The merge rests on
/// that: one period's resets lie within this of each other, and different periods' are further
/// apart than this.
const PERIOD: i64 = 600;

/// What's known of one window with a reset time, from every reading of it (`Facts`).
#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    /// When its period resets: the latest of the resets its readings gave.
    pub resets_at: i64,
    /// The most used any reading of this period gave.
    pub used: f64,
    /// When a response last confirmed it: the latest of its readings' times, with no clock in it.
    pub at: i64,
    /// The time of the latest reading that was correctly dated (not after the clock) when it was
    /// merged, dropped at any later merge that finds it after the clock: the age shown, and what
    /// retires the fact by age, while `at` is from a clock since put back (`FUTURE`). It's one
    /// value, so after a clock step the line can show `(age unknown)`, or an age too young by the
    /// step, until the next correctly dated reading. Which readings count depends on the clock
    /// when each was merged, so after a clock step, until the clock has passed every reading's
    /// date, the age label and when the fact expires can depend on the order, and with when it
    /// expires, whether a reading with no reset time shows in its place (see "Usage limits" in
    /// docs/design.md). After that it's unused, and the number is the same whatever the order.
    pub dated: Option<i64>,
}

impl Fact {
    /// The two merged. Readings of a later period replace an earlier one's, and readings of an
    /// earlier period say nothing. Within a period, the greater percent and the later times: use
    /// only grows within a period. The merge is the same in any order, any grouping, and with any
    /// reading given twice, so neither the order nor which sessions are still open decides the
    /// number shown, and nothing is ever chosen against.
    ///
    /// Data that breaks the assumption under `PERIOD` (resets drifting further than it within one
    /// period) still merges to one of the facts given, or their mix, without looping or failing:
    /// only the order of the merges may then decide which period stands.
    fn merge(&self, other: &Fact) -> Fact {
        let (a, b) = (self.resets_at, other.resets_at);
        if a.abs_diff(b) > PERIOD.unsigned_abs() {
            return if a > b { self.clone() } else { other.clone() };
        }
        Fact {
            resets_at: a.max(b),
            used: self.used.max(other.used),
            at: self.at.max(other.at),
            dated: self.dated.max(other.dated),
        }
    }
}

/// A reading of a window with no reset time: when, and how much was used.
type Bare = (i64, f64);

/// A window as shown, with when it was last confirmed, or none when that can't be told.
type Shown = (Window, Option<i64>);

/// The later of two bare readings; of one second, the greater percent.
fn later(a: Option<Bare>, b: Option<Bare>) -> Option<Bare> {
    match (a, b) {
        (Some(x), Some(y)) => {
            Some(if x.0.cmp(&y.0).then(x.1.total_cmp(&y.1)).is_ge() { x } else { y })
        }
        (x, None) => x,
        (None, y) => y,
    }
}

/// Everything known of one window of an account's limits: the readings that gave a reset time,
/// merged into a `Fact`, and beside them those that gave none, which can't be placed in a period.
/// Of those, the later reading stands, kept apart by whether it was dated after the clock when it
/// was merged, so one from a clock since put back can't hide correctly dated ones (`shown`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slot {
    reset: Option<Fact>,
    bare: Option<Bare>,
    bare_ahead: Option<Bare>,
}

impl Slot {
    /// What the footer shows of this window at `now`, and from when, if that can be told: the
    /// fact with a reset while it still says anything (`Window::live`), otherwise the latest bare
    /// reading since its reset not dated after now (one dated after now only when there's no
    /// other).
    fn shown(&self, minutes: i64, now: i64) -> Option<Shown> {
        let real = |at: i64| at <= now.saturating_add(FUTURE);
        if let Some(f) = &self.reset {
            let age = if real(f.at) { Some(f.at) } else { f.dated.filter(|d| real(*d)) };
            let w = Window { minutes, resets_at: Some(f.resets_at), used: f.used };
            // With its age unknown, only its reset can retire it.
            if w.live(age.unwrap_or(now), now) {
                return Some((w, age));
            }
        }
        let bare = |b: Bare| Window { minutes, resets_at: None, used: b.1 };
        // A bare reading from before a reset the fact knows has passed is of the last period.
        let after_reset = |b: &Bare| self.reset.as_ref().is_none_or(|f| b.0 >= f.resets_at);
        let bare_now = self.bare.filter(after_reset);
        let bare_ahead = self.bare_ahead.filter(after_reset);
        let dated = later(bare_now.filter(|b| real(b.0)), bare_ahead.filter(|b| real(b.0)));
        match dated.filter(|b| bare(*b).live(b.0, now)) {
            Some(b) => Some((bare(b), Some(b.0))),
            // None correctly dated and live: one dated after the clock, if there is one.
            None => later(bare_now, bare_ahead).filter(|b| !real(b.0)).map(|b| (bare(b), None)),
        }
    }
}

/// Every reading of the accounts' limits, merged window by window into what's known of each
/// window for each CLI (`Slot`): every session of one taskman runs its CLI with the same login,
/// so they're its account's. A reading is merged in when it's read, and stays merged whatever
/// becomes of its session (a ticket closed, an agent renamed): a fact goes from the line only
/// when its period resets or it's older than its window. It lives in memory only, so a restart of
/// taskman starts again from the records there are.
///
/// taskman can't tell accounts apart. With sessions on two accounts of one CLI, their windows'
/// resets are rarely within `PERIOD`, so the account whose window resets later shows, whatever
/// its percent, and the other is hidden. A percent a provider lowers within a period (a limit
/// raised mid-week) shows higher until the reset.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Facts(std::collections::BTreeMap<(String, i64), Slot>);

impl Facts {
    /// Merges `reading` in, a window at a time, the clock reading `now`.
    pub fn fold(&mut self, reading: &Reading, now: i64) {
        if reading.cli().is_none() {
            return;
        }
        let real = |at: i64| at <= now.saturating_add(FUTURE);
        let ahead = !real(reading.at);
        for w in &reading.windows {
            let slot = self.0.entry((reading.cli.clone(), w.minutes)).or_default();
            // A time that was correctly dated when it was merged but is after the clock now is
            // from a clock since put back: it no longer counts as correctly dated.
            if let Some(f) = &mut slot.reset {
                f.dated = f.dated.filter(|d| real(*d));
            }
            if slot.bare.is_some_and(|b| !real(b.0)) {
                slot.bare_ahead = later(slot.bare_ahead, slot.bare.take());
            }
            match w.resets_at {
                Some(resets_at) => {
                    let new = Fact {
                        resets_at,
                        used: w.used,
                        at: reading.at,
                        dated: (!ahead).then_some(reading.at),
                    };
                    slot.reset = Some(match &slot.reset {
                        Some(f) => f.merge(&new),
                        None => new,
                    });
                }
                None if ahead => {
                    slot.bare_ahead = later(slot.bare_ahead, Some((reading.at, w.used)));
                }
                None => slot.bare = later(slot.bare, Some((reading.at, w.used))),
            }
        }
    }

    /// Whether any reading of `cli`'s limits has been merged, live or not: its login reports
    /// usage limits, which are then the truth for it (`line_with`).
    pub fn reported(&self, cli: Cli) -> bool {
        self.0.keys().any(|(c, _)| *c == cli.label())
    }

    /// How used `cli`'s week is at `now`, in percent, as the footer shows it. None with no live
    /// reading of it: before a first response, and from its reset to the next one.
    pub fn week(&self, cli: Cli, now: i64) -> Option<f64> {
        let slot = self.0.get(&(cli.label().to_string(), WEEK))?;
        slot.shown(WEEK, now).map(|(window, _)| window.used)
    }

    /// How used `cli`'s week is at `now` as far as the user's limit on it goes: as the footer
    /// shows it (`week`), but for a reading with no reset time, which counts for `BARE_HOLDS`
    /// after it was taken and no longer. None then, as with no reading: nothing is held on what
    /// isn't known, and the next response's reading counts afresh.
    pub fn week_held(&self, cli: Cli, now: i64) -> Option<f64> {
        let slot = self.0.get(&(cli.label().to_string(), WEEK))?;
        let (window, at) = slot.shown(WEEK, now)?;
        let recent = || at.is_some_and(|at| now.saturating_sub(at) < BARE_HOLDS);
        (window.resets_at.is_some() || recent()).then_some(window.used)
    }

    /// The limits as the footer shows them at `now`, in the longest form `room` columns hold, with
    /// `selected` the selected session's CLI. None with nothing to show.
    ///
    /// A CLI with no live window shows `estimate` instead when that's its own: the month's
    /// spend against a cap the user set, for a login that reports no limits (`spend`). Whether
    /// there is one is the caller's to say, by the one rule (`App::estimate`, `App::limit_unit`):
    /// none once any reading of the CLI's limits has been merged, live or not, so between a
    /// window's reset and the next response the CLI shows nothing, as before. There the cost
    /// counts what the plan covers too, so it says nothing of what's left of any extra credit.
    ///
    /// A CLI with nothing to show still has a part when it's the selected session's and another
    /// CLI's number is on the line, which would otherwise read as this session's: no reading yet.
    ///
    /// `limit` is the percent of its week the user limits a CLI to, where one is in use: a week
    /// that has reached it says so, with its reset (`reached`). The estimate says it at the cap.
    pub fn line_with(
        &self,
        now: i64,
        room: usize,
        selected: Option<Cli>,
        estimate: Option<&Estimate>,
        limit: &dyn Fn(Cli) -> Option<u8>,
    ) -> Option<String> {
        let parts: Vec<(Cli, Option<String>)> = Cli::ALL
            .into_iter()
            .map(|cli| {
                let live: Vec<Shown> = self
                    .0
                    .iter()
                    .filter(|((c, _), _)| *c == cli.label())
                    .filter_map(|((_, minutes), slot)| slot.shown(*minutes, now))
                    .collect();
                let number = match estimate.filter(|e| e.cli == cli) {
                    _ if !live.is_empty() => Some(part(cli, &live, now, limit(cli))),
                    Some(estimate) => Some(spent(estimate, now)),
                    None => None,
                };
                (cli, number)
            })
            .collect();
        line(&parts, room, selected)
    }

    /// The limits alone, with no estimate of the spend and no limit of the user's own.
    #[cfg(test)]
    pub fn line(&self, now: i64, room: usize, selected: Option<Cli>) -> Option<String> {
        self.line_with(now, room, selected, None, &|_| None)
    }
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

/// A percent to a tenth, rounded down, as the footer shows it.
fn floored(used: f64) -> f64 {
    // A hair up first, so a tenth that floating point puts just below itself isn't lost.
    (used * 10.0 + 1e-6).floor() / 10.0
}

/// A percent as the footer shows it: whole when it is, else to a tenth, rounded down, so it
/// never says 100 before the limit is reached. Under a tenth but above nothing is "<0.1", so 0
/// means nothing used.
pub fn percent(used: f64) -> String {
    let tenths = floored(used) * 10.0;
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

/// What the footer says when a CLI has no live reading: nothing has come from it yet. Words, so
/// it can't be read as a number.
pub const NO_READING: &str = "no reading yet";

/// How used a window is before its reset shows: near the limit, when to wait is what matters.
const NEAR: f64 = 90.0;

/// Whether a week `used` percent used has reached the `limit` percent the user set for it: by
/// the percent the footer shows, so the line never has a number under the limit beside sessions
/// that stopped for it.
pub fn reached(used: f64, limit: u8) -> bool {
    floored(used) >= f64::from(limit)
}

/// One CLI's part of the footer: the percent of each of its live windows, each with when it was
/// last confirmed, or none when that can't be told, at `now`. Always named: the line is each
/// CLI's account's, not the selected session's. Windows are named only when there's more than
/// one; a reset shows only near the limit (`NEAR`), or with the week at `limit`, the user's own
/// for the CLI, which is then said too.
fn part(cli: Cli, windows: &[Shown], now: i64, limit: Option<u8>) -> String {
    let text: Vec<String> = windows
        .iter()
        .map(|(w, _)| {
            let name =
                if windows.len() > 1 { format!("{} ", label(w.minutes)) } else { String::new() };
            let stopped = limit.filter(|limit| w.minutes == WEEK && reached(w.used, *limit));
            let resets =
                w.resets_at.map(|at| format!("resets in {}", until(at.saturating_sub(now))));
            let note = match (stopped, resets) {
                (Some(limit), Some(resets)) => format!(" (limit {limit}%, {resets})"),
                (Some(limit), None) => format!(" (limit {limit}%)"),
                // By the percent shown, so "90%" always has its reset beside it.
                (None, Some(resets)) if floored(w.used) >= NEAR => format!(" ({resets})"),
                (None, _) => String::new(),
            };
            format!("{name}{}%{note}", percent(w.used))
        })
        .collect();
    format!("{}: {}{}", cli.label(), text.join(", "), age(windows, now))
}

/// How old a CLI's part is, once that's worth saying: as old as the oldest number shown, at
/// `now`. One whose time is only from a clock since put back can't be told.
fn age(windows: &[Shown], now: i64) -> String {
    let ahead = windows.iter().any(|(_, at)| at.is_none());
    let oldest = windows.iter().filter_map(|(_, at)| *at).min().unwrap_or(now);
    let age = now.saturating_sub(oldest);
    if ahead {
        " (age unknown)".to_string()
    } else if age > OLD {
        format!(" ({})", util::ago_words(age))
    } else {
        String::new()
    }
}

/// The whole percent of the cap an estimate shows, rounded down: a tenth would claim more than
/// an estimate knows, and it never says 100 before the cap.
fn whole(estimate: &Estimate) -> f64 {
    // A number that isn't one would stay so through `clamp`.
    let used = if estimate.used.is_nan() { 0.0 } else { estimate.used.clamp(0.0, MOST_USED) };
    // A hair up first, so a whole percent that floating point puts just below itself isn't lost.
    (used + 1e-6).floor()
}

/// Whether the month's spend has reached the cap, which is the user's limit where the estimate
/// shows: by the percent the footer shows, as `reached` is.
pub fn over(estimate: &Estimate) -> bool {
    whole(estimate) >= 100.0
}

/// A CLI's part of the footer where its login reports no limits and the user set a cap: the
/// month's spend as a share of the cap, at `now`. Marked as the estimate it is (`~`): it counts
/// what Claude Code said this machine's sessions cost, not what the account was billed. A whole
/// percent (`whole`). When the cap resets shows near it, as a window's does, and at the cap and
/// past it, where it's said to be the limit: sessions stop there.
fn spent(estimate: &Estimate, now: i64) -> String {
    let whole = whole(estimate);
    let resets = format!("resets in {}", until(estimate.resets_at.saturating_sub(now)));
    let note = if over(estimate) {
        format!(" (limit, {resets})")
    } else if whole >= NEAR {
        format!(" ({resets})")
    } else {
        String::new()
    };
    format!("{}: ~{whole:.0}%{note}", estimate.cli.label())
}

/// The footer's text, each CLI's number being in `parts` where it has one: the first of these
/// that fits in `room`. Every CLI's number, and for `selected`, the selected session's CLI, that
/// there's no reading yet when it has none and another's number is on the line; `selected`'s
/// number alone, so a short row keeps the number about the session in view (a placeholder alone
/// has nothing beside it to be misread); nothing.
fn line(parts: &[(Cli, Option<String>)], room: usize, selected: Option<Cli>) -> Option<String> {
    let numbers = parts.iter().any(|(_, number)| number.is_some());
    let shown: Vec<(Cli, bool, String)> = parts
        .iter()
        .filter_map(|(cli, number)| match number {
            Some(text) => Some((*cli, true, text.clone())),
            None if numbers && selected == Some(*cli) => {
                Some((*cli, false, format!("{}: {NO_READING}", cli.label())))
            }
            None => None,
        })
        .collect();
    let all: Vec<&str> = shown.iter().map(|(.., text)| text.as_str()).collect();
    let alone = shown
        .iter()
        .find(|(cli, number, _)| Some(*cli) == selected && *number)
        .filter(|_| shown.len() > 1)
        .map(|(.., text)| text.clone());
    std::iter::once(all.join(" · ")).chain(alone).find(|t| !t.is_empty() && util::width(t) <= room)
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

    /// Toward the user's limit a week's reading counts as the footer shows it, but for one with
    /// no reset time: taskman can't know when that week ends, so it counts for an hour from when
    /// it was taken, and one dated after the clock, whose age can't be told, not at all.
    #[test]
    fn a_week_with_no_reset_time_counts_toward_a_limit_for_an_hour() {
        let bare =
            |at: i64| claude(at, vec![Window { minutes: WEEK, resets_at: None, used: 90.0 }]);
        let held = |r: &Reading, now: i64| {
            let mut all = Facts::default();
            all.fold(r, now);
            (all.week(Cli::Claude, now), all.week_held(Cli::Claude, now))
        };
        // With a reset time: as shown, for as long as it's shown.
        let reset = claude(NOW - 5 * 86400, vec![week(90.0, 3600)]);
        assert_eq!(held(&reset, NOW), (Some(90.0), Some(90.0)));
        assert_eq!(held(&reset, NOW + 3600), (None, None));
        // With none: shown for the week, counted for the hour.
        assert_eq!(held(&bare(NOW - 60), NOW), (Some(90.0), Some(90.0)));
        assert_eq!(held(&bare(NOW - 3599), NOW), (Some(90.0), Some(90.0)));
        assert_eq!(held(&bare(NOW - 3600), NOW), (Some(90.0), None));
        assert_eq!(held(&bare(NOW - 86400), NOW), (Some(90.0), None));
        // Dated well after the clock, it's shown for want of another and counts for nothing.
        assert_eq!(held(&bare(NOW + 86400), NOW), (Some(90.0), None));
        // No reading, no number.
        assert_eq!(Facts::default().week_held(Cli::Claude, NOW), None);
        assert_eq!(facts(&[&bare(NOW - 60)]).week_held(Cli::Codex, NOW), None);
    }

    /// The facts of `readings`, merged in that order with the clock at `NOW`.
    fn facts(readings: &[&Reading]) -> Facts {
        let mut all = Facts::default();
        for r in readings {
            all.fold(r, NOW);
        }
        all
    }

    /// The line for whole readings, one for each CLI, each merged as of its own time.
    fn line_of(
        readings: &[Reading],
        now: i64,
        room: usize,
        selected: Option<Cli>,
    ) -> Option<String> {
        let mut all = Facts::default();
        for r in readings {
            all.fold(r, r.at);
        }
        all.line(now, room, selected)
    }

    /// Every window `all` shows at `now` in full, each CLI named: its percent, its reset and the
    /// CLI's age. What the merge tests check, as the footer leaves a reset out until it's near
    /// (`NEAR`); its own text is tested in `the_line_says_each_window_its_percent_and_its_age`.
    fn long(all: &Facts, now: i64) -> Option<String> {
        let parts: Vec<String> = Cli::ALL
            .into_iter()
            .filter_map(|cli| {
                let shown: Vec<Shown> = all
                    .0
                    .iter()
                    .filter(|((c, _), _)| *c == cli.label())
                    .filter_map(|((_, minutes), slot)| slot.shown(*minutes, now))
                    .collect();
                let text: Vec<String> = shown
                    .iter()
                    .map(|(w, _)| {
                        let used = format!("{} {}% used", label(w.minutes), percent(w.used));
                        match w.resets_at {
                            Some(at) => {
                                format!("{used}, resets in {}", until(at.saturating_sub(now)))
                            }
                            None => used,
                        }
                    })
                    .collect();
                let age = age(&shown, now);
                (!shown.is_empty()).then(|| format!("{} {}{age}", cli.label(), text.join(" · ")))
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// The month's spend as `used` percent of the cap, which resets in `resets_in` seconds.
    fn spend(used: f64, resets_in: i64) -> Estimate {
        Estimate { cli: Cli::Claude, used, resets_at: NOW + resets_in }
    }

    /// A week at the limit the user set for its CLI says so, with its reset whatever its
    /// percent, as sessions stop there: each CLI by its own limit, and only its week.
    #[test]
    fn a_week_at_the_users_limit_says_so() {
        let five = Window { minutes: FIVE_HOURS, resets_at: Some(NOW + 3 * 3600), used: 85.0 };
        let all = facts(&[
            &claude(NOW, vec![five, week(83.0, 2 * 86400 + 4 * 3600)]),
            &codex(NOW, vec![week(83.0, 86400)]),
        ]);
        let line =
            |limit: &dyn Fn(Cli) -> Option<u8>| all.line_with(NOW, 200, None, None, limit).unwrap();
        assert_eq!(line(&|_| None), "Claude: 5h 85%, week 83% · Codex: 83%");
        // Claude's alone: its five hours aren't what's limited, and Codex has its own.
        let claude_80 = |cli: Cli| (cli == Cli::Claude).then_some(80u8);
        assert_eq!(
            line(&claude_80),
            "Claude: 5h 85%, week 83% (limit 80%, resets in 2d 4h) · Codex: 83%"
        );
        let codex_83 = |cli: Cli| (cli == Cli::Codex).then_some(83u8);
        assert_eq!(
            line(&codex_83),
            "Claude: 5h 85%, week 83% · Codex: 83% (limit 83%, resets in 1d)"
        );
        // Under the limit, nothing: by the percent as shown.
        assert_eq!(line(&|_| Some(84)), "Claude: 5h 85%, week 83% · Codex: 83%");
        assert!(reached(83.0, 83) && !reached(82.94, 83) && reached(82.999_999_95, 83));
        assert!(reached(100.0, 100) && !reached(99.99, 100) && reached(104.0, 100));
        // With no reset time, the limit alone.
        let bare = Window { minutes: WEEK, resets_at: None, used: 96.0 };
        let bare = facts(&[&codex(NOW, vec![bare])]);
        assert_eq!(
            bare.line_with(NOW, 200, None, None, &|_| Some(95)).unwrap(),
            "Codex: 96% (limit 95%)"
        );
        // Past 90% and at the limit: the limit, with the one reset.
        let high = facts(&[&claude(NOW, vec![week(96.0, 3 * 3600)])]);
        assert_eq!(
            high.line_with(NOW, 200, None, None, &|_| Some(95)).unwrap(),
            "Claude: 96% (limit 95%, resets in 3h)"
        );
    }

    #[test]
    fn the_spend_against_a_cap_shows_where_a_cli_has_no_limits() {
        let (cl, cx) = (Some(Cli::Claude), Some(Cli::Codex));
        let none = Facts::default();
        let line = |all: &Facts, e: &Estimate, room, selected| {
            all.line_with(NOW, room, selected, Some(e), &|_| None)
        };
        // Marked as an estimate, to a tenth and rounded down, as a window's percent is.
        assert_eq!(line(&none, &spend(43.0, 86400), 200, None).unwrap(), "Claude: ~43%");
        assert_eq!(line(&none, &spend(43.97, 86400), 200, cl).unwrap(), "Claude: ~43%");
        assert_eq!(line(&none, &spend(0.0, 86400), 200, None).unwrap(), "Claude: ~0%");
        assert_eq!(line(&none, &spend(0.04, 86400), 200, None).unwrap(), "Claude: ~0%");
        // When the cap resets shows from 90%; at the cap and past it, that it's the limit.
        assert_eq!(line(&none, &spend(89.99, 3 * 86400), 200, None).unwrap(), "Claude: ~89%");
        assert_eq!(
            line(&none, &spend(90.0, 3 * 86400), 200, None).unwrap(),
            "Claude: ~90% (resets in 3d)"
        );
        assert_eq!(
            line(&none, &spend(99.99, 3 * 86400), 200, None).unwrap(),
            "Claude: ~99% (resets in 3d)"
        );
        assert!(!over(&spend(99.99, 0)) && over(&spend(100.0, 0)) && over(&spend(112.5, 0)));
        assert!(!over(&spend(f64::NAN, 0)) && over(&spend(f64::INFINITY, 0)));
        assert_eq!(
            line(&none, &spend(100.0, 3 * 86400), 200, None).unwrap(),
            "Claude: ~100% (limit, resets in 3d)"
        );
        assert_eq!(
            line(&none, &spend(112.5, 5 * 3600), 200, None).unwrap(),
            "Claude: ~112% (limit, resets in 5h)"
        );
        // A whole percent that floating point puts just below itself.
        assert_eq!(line(&none, &spend(0.29 * 100.0, 86400), 200, None).unwrap(), "Claude: ~29%");
        // An amount that isn't one can't break the line.
        for odd in [f64::NAN, f64::INFINITY, -5.0, 1e300] {
            assert!(line(&none, &spend(odd, 86400), 200, None).unwrap().starts_with("Claude: ~"));
        }
        // With none, the line is as it was.
        assert_eq!(none.line_with(NOW, 200, cl, None, &|_| None), None);

        // A live window is what shows, whatever estimate comes with it.
        let limits = facts(&[&claude(NOW, vec![week(28.0, 3 * 86400)])]);
        assert_eq!(line(&limits, &spend(43.0, 86400), 200, cl).unwrap(), "Claude: 28%");
        // Whether an estimate comes at all is the caller's one rule (`App::estimate`): none for
        // a login that has reported limits, which then shows nothing from a reset to its next
        // response (`footer_usage_limits_show_rather_than_the_spend_against_a_cap`).
        let after = |now| limits.line_with(now, 200, cl, None, &|_| None);
        assert!(after(NOW + 3 * 86400 - 1).unwrap().starts_with("Claude: 28% ("));
        assert_eq!(after(NOW + 3 * 86400), None);
        // Codex's limits say nothing of Claude's login.
        let codex_only = facts(&[&codex(NOW, vec![week(1.0, 3 * 86400)])]);
        let e = spend(43.0, 86400);
        assert_eq!(
            codex_only.line_with(NOW + 3 * 86400, 200, cl, Some(&e), &|_| None).unwrap(),
            "Claude: ~43%"
        );

        // It's Claude's number: beside Codex's, and what a Codex session's "no reading yet" is
        // said beside.
        let codex = facts(&[&codex(NOW, vec![week(1.0, 3 * 86400)])]);
        assert_eq!(line(&codex, &spend(43.0, 86400), 200, cl).unwrap(), "Claude: ~43% · Codex: 1%");
        assert_eq!(
            line(&none, &spend(43.0, 86400), 200, cx).unwrap(),
            "Claude: ~43% · Codex: no reading yet"
        );
        // Short of room: the selected session's alone, then nothing.
        assert_eq!(line(&codex, &spend(43.0, 86400), 23, cl).unwrap(), "Claude: ~43%");
        assert_eq!(line(&codex, &spend(43.0, 86400), 23, cx).unwrap(), "Codex: 1%");
        assert_eq!(line(&none, &spend(43.0, 86400), 12, cl).unwrap(), "Claude: ~43%");
        assert_eq!(line(&none, &spend(43.0, 86400), 11, cl), None);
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
        let all = facts(&[&other, &saved]);
        assert_eq!(
            long(&all, NOW + 3600).unwrap(),
            "Claude week 25% used, resets in 23h (59m ago)"
        );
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
            r#"{"api_ms":3408,"at":1795780000,"cli":"Claude","windows":[{"minutes":10080,"resets_at":1795971600,"used":25.0}]}"#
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
        // A newer release's fields, an older one's cost, and odd values, which read as none.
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
            let all = facts(&[&r]);
            all.line(0, 200, Some(Cli::Codex));
            all.line(i64::MAX, 200, Some(Cli::Codex));
            all.line(i64::MIN, 200, Some(Cli::Codex));
        }
        // A CLI this release doesn't know has no line.
        let other = Reading { cli: "Other".into(), ..claude(NOW, vec![week(5.0, 60)]) };
        assert_eq!(long(&facts(&[&other]), NOW), None);
    }

    fn five(used: f64, resets_in: i64) -> Window {
        Window { minutes: FIVE_HOURS, resets_at: Some(NOW + resets_in), used }
    }

    /// The fact kept for `cli`'s window of `minutes`.
    fn fact<'a>(all: &'a Facts, cli: &str, minutes: i64) -> &'a Fact {
        all.0[&(cli.to_string(), minutes)].reset.as_ref().unwrap()
    }

    #[test]
    fn each_window_shows_the_most_any_reading_of_its_period_gave() {
        assert_eq!(long(&Facts::default(), NOW), None);
        // A five-hour reading from a session since closed, and an older week from another: each
        // window has its own fact, and the week stays once the five hours reset.
        let a = claude(NOW - 30, vec![five(90.0, 60)]);
        let b = claude(NOW - 2400, vec![week(60.0, 86400)]);
        for order in [[&a, &b], [&b, &a]] {
            let all = facts(&order);
            assert_eq!(
                long(&all, NOW).unwrap(),
                "Claude 5h 90% used, resets in 1m · week 60% used, resets in 1d (40m ago)"
            );
            assert_eq!(
                long(&all, NOW + 120).unwrap(),
                "Claude week 60% used, resets in 23h 58m (42m ago)"
            );
        }
        // Two readings of one period from the same second: the greater stands, in either order.
        let c = claude(NOW, vec![week(80.0, 86400)]);
        let d = claude(NOW, vec![week(81.0, 86400)]);
        assert_eq!(facts(&[&c, &d]), facts(&[&d, &c]));
        assert_eq!(long(&facts(&[&c, &d]), NOW).unwrap(), "Claude week 81% used, resets in 1d");
        // One reading names the week, another the same week lower, a third the five hours only.
        let e = claude(NOW, vec![week(60.0, 86400)]);
        let f = claude(NOW, vec![five(10.0, 3600)]);
        assert_eq!(
            long(&facts(&[&c, &e, &f]), NOW).unwrap(),
            "Claude 5h 10% used, resets in 1h · week 80% used, resets in 1d"
        );
        // Two windows of one length in one record are merged like any two readings.
        let twice = claude(NOW, vec![week(10.0, 86400), week(50.0, 86400)]);
        let g = claude(NOW, vec![week(30.0, 86400)]);
        assert_eq!(facts(&[&twice, &g]), facts(&[&g, &twice]));
        assert_eq!(long(&facts(&[&twice, &g]), NOW).unwrap(), "Claude week 50% used, resets in 1d");
        // Codex's are its own account's.
        let h = codex(NOW - 30, vec![week(5.0, 90000)]);
        assert_eq!(
            long(&facts(&[&c, &h]), NOW).unwrap(),
            "Claude week 80% used, resets in 1d · Codex week 5% used, resets in 1d 1h"
        );
        // A CLI this release doesn't know has no fact.
        let other = Reading { cli: "Other".into(), ..claude(NOW, vec![week(5.0, 60)]) };
        assert_eq!(facts(&[&other]), Facts::default());
    }

    #[test]
    fn a_later_period_replaces_an_earlier_one_and_never_the_reverse() {
        // 90% of a week, then the week resets early: the new period's 5% stands...
        let old = claude(NOW - 600, vec![week(90.0, 86400)]);
        let new = claude(NOW, vec![week(5.0, 86400 * 4)]);
        assert_eq!(long(&facts(&[&old, &new]), NOW).unwrap(), "Claude week 5% used, resets in 4d");
        // ...and a reading of the old period read afterwards says nothing.
        let stale = claude(NOW + 5, vec![week(95.0, 86400)]);
        assert_eq!(
            long(&facts(&[&old, &new, &stale]), NOW + 60).unwrap(),
            "Claude week 5% used, resets in 3d 23h"
        );
        // Resets within `PERIOD` of each other are one period, exactly `PERIOD` apart included:
        // the latest reset and the greatest percent are kept.
        let wobble = claude(NOW, vec![week(6.0, 86400 * 4 + PERIOD)]);
        let all = facts(&[&new, &wobble]);
        let kept =
            Fact { resets_at: NOW + 86400 * 4 + PERIOD, used: 6.0, at: NOW, dated: Some(NOW) };
        assert_eq!(fact(&all, "Claude", WEEK), &kept);
        let lower = claude(NOW, vec![week(1.0, 86400 * 4 + PERIOD)]);
        assert_eq!(fact(&facts(&[&new, &lower]), "Claude", WEEK).used, 5.0);
        // A second more, and it's a later period's.
        let next = claude(NOW, vec![week(1.0, 86400 * 4 + PERIOD + 1)]);
        assert_eq!(fact(&facts(&[&new, &next]), "Claude", WEEK).used, 1.0);
    }

    #[test]
    fn a_window_with_no_reset_time_is_the_later_readings() {
        let bare =
            |at: i64, used: f64| codex(at, vec![Window { minutes: WEEK, resets_at: None, used }]);
        // The later reading stands, lower or not; of one second, the greater, in either order.
        let line = |rs: [&Reading; 2]| long(&facts(&rs), NOW).unwrap();
        assert_eq!(line([&bare(NOW, 30.0), &bare(NOW - 60, 40.0)]), "Codex week 30% used");
        assert_eq!(line([&bare(NOW - 60, 40.0), &bare(NOW, 30.0)]), "Codex week 30% used");
        assert_eq!(line([&bare(NOW, 30.0), &bare(NOW, 40.0)]), "Codex week 40% used");
        assert_eq!(line([&bare(NOW, 40.0), &bare(NOW, 30.0)]), "Codex week 40% used");
        // One with a reset time shows while it's live...
        let placed = codex(NOW - 600, vec![week(20.0, 86400)]);
        for order in [[&placed, &bare(NOW, 30.0)], [&bare(NOW, 30.0), &placed]] {
            assert_eq!(line(order), "Codex week 20% used, resets in 1d");
        }
        // ...and once its period has reset, a bare reading since does, but not one from before.
        let after =
            codex(NOW + 86400 + 60, vec![Window { minutes: WEEK, resets_at: None, used: 0.0 }]);
        let mut all = facts(&[&placed, &bare(NOW, 30.0)]);
        assert_eq!(long(&all, NOW + 86400 + 120), None);
        all.fold(&after, NOW + 86400 + 60);
        assert_eq!(long(&all, NOW + 86400 + 120).unwrap(), "Codex week 0% used");
        // A bare reading from a clock that was ahead doesn't hide correctly dated ones...
        let ahead = bare(NOW + 86400 * 3, 99.0);
        for order in [[&ahead, &bare(NOW, 30.0)], [&bare(NOW, 30.0), &ahead]] {
            assert_eq!(line(order), "Codex week 30% used");
        }
        // ...shows, of unknown age, when it's the only one...
        assert_eq!(long(&facts(&[&ahead]), NOW).unwrap(), "Codex week 99% used (age unknown)");
        // ...and once the clock reaches its date, it's the latest.
        let all = facts(&[&ahead, &bare(NOW, 30.0)]);
        assert_eq!(long(&all, NOW + 86400 * 3).unwrap(), "Codex week 99% used");
        // One merged while the clock was an hour ahead, then the clock is put right: the next
        // correctly dated reading shows.
        let mut all = Facts::default();
        all.fold(&bare(NOW + 3600, 99.0), NOW + 3600);
        all.fold(&bare(NOW, 30.0), NOW);
        assert_eq!(long(&all, NOW).unwrap(), "Codex week 30% used");
        // Once the correctly dated one has expired, an ahead one shows, of unknown age.
        let mut all = Facts::default();
        all.fold(&bare(NOW - 86400 * 8, 10.0), NOW);
        all.fold(&bare(NOW + 3600, 99.0), NOW);
        assert_eq!(long(&all, NOW).unwrap(), "Codex week 99% used (age unknown)");
        // Since a reset is from the second of the reset on.
        let at_reset = |at: i64| {
            let mut all = facts(&[&placed]);
            all.fold(&bare(at, 0.0), NOW + 86400 + 60);
            long(&all, NOW + 86400 + 60)
        };
        assert_eq!(at_reset(NOW + 86400).unwrap(), "Codex week 0% used");
        assert_eq!(at_reset(NOW + 86400 - 1), None);
    }

    #[test]
    fn the_age_is_the_oldest_numbers_and_correctly_dated_times_give_it() {
        // The five hours confirmed now, the week an hour ago: the line is as old as the week.
        let both = facts(&[
            &claude(NOW, vec![five(10.0, 3600)]),
            &claude(NOW - 3600, vec![week(20.0, 86400)]),
        ]);
        assert_eq!(
            long(&both, NOW).unwrap(),
            "Claude 5h 10% used, resets in 1h · week 20% used, resets in 1d (1h ago)"
        );
        // A reading from a clock 40 minutes ahead, merged while it was: its number counts...
        let ahead = claude(NOW + 2400, vec![week(26.0, 86400)]);
        let mut all = Facts::default();
        all.fold(&ahead, NOW + 2400);
        // ...the clock is put right, and its age can't be told...
        assert_eq!(long(&all, NOW).unwrap(), "Claude week 26% used, resets in 1d (age unknown)");
        assert_eq!(all.line(NOW, 25, None).unwrap(), "Claude: 26% (age unknown)");
        // ...until a correctly dated reading of the period comes: the number is still the
        // greatest, and the age is the correctly dated one's.
        all.fold(&claude(NOW - 1000, vec![week(25.0, 86400)]), NOW);
        assert_eq!(long(&all, NOW).unwrap(), "Claude week 26% used, resets in 1d (16m ago)");
        // Once the clock reaches the ahead reading's date, that's the latest.
        assert_eq!(long(&all, NOW + 2400).unwrap(), "Claude week 26% used, resets in 23h 20m");
        // A few seconds ahead is the same clock read a moment apart, when merged and when shown;
        // a second more is a clock ahead.
        let soon = facts(&[&claude(NOW + FUTURE, vec![week(25.0, 86400)])]);
        assert_eq!(long(&soon, NOW).unwrap(), "Claude week 25% used, resets in 1d");
        assert_eq!(fact(&soon, "Claude", WEEK).dated, Some(NOW + FUTURE));
        let past = facts(&[&claude(NOW + FUTURE + 1, vec![week(25.0, 86400)])]);
        assert_eq!(fact(&past, "Claude", WEEK).dated, None);
        assert_eq!(long(&past, NOW).unwrap(), "Claude week 25% used, resets in 1d (age unknown)");
        let bare = |at: i64| codex(at, vec![Window { minutes: WEEK, resets_at: None, used: 5.0 }]);
        let slot = |all: Facts| all.0[&("Codex".to_string(), WEEK)].clone();
        let soon = slot(facts(&[&bare(NOW + FUTURE)]));
        assert_eq!((soon.bare, soon.bare_ahead), (Some((NOW + FUTURE, 5.0)), None));
        let past = slot(facts(&[&bare(NOW + FUTURE + 1)]));
        assert_eq!((past.bare, past.bare_ahead), (None, Some((NOW + FUTURE + 1, 5.0))));
        // With two windows, either one's age unknown makes the line's.
        let mut two = facts(&[&claude(NOW, vec![week(20.0, 86400)])]);
        two.fold(&claude(NOW + 2400, vec![five(10.0, 3600 * 4)]), NOW + 2400);
        assert_eq!(
            long(&two, NOW).unwrap(),
            "Claude 5h 10% used, resets in 4h · week 20% used, resets in 1d (age unknown)"
        );
    }

    #[test]
    fn data_that_breaks_the_period_assumption_still_merges_sanely() {
        // Resets drifting 8 minutes at a time, so the first and last are further apart than a
        // period allows: whichever order, the answer is one of the readings' periods with a
        // percent one of them gave, and nothing fails.
        let drift: Vec<Reading> = (0..3)
            .map(|i| {
                let used = [50.0, 40.0, 30.0][usize::try_from(i).unwrap()];
                claude(NOW + i, vec![week(used, 86400 + 480 * i)])
            })
            .collect();
        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2], [0, 2, 1]] {
            let all = facts(&order.map(|i| &drift[i]));
            let f = fact(&all, "Claude", WEEK);
            assert!(drift.iter().any(|r| r.windows[0].resets_at == Some(f.resets_at)));
            assert!([50.0, 40.0, 30.0].contains(&f.used), "{f:?}");
            assert!(long(&all, NOW).is_some());
        }
    }

    /// A reading for the property tests: a CLI, a time, and up to three windows, each the five
    /// hours or the week, in one of three periods (a day apart, each reset wobbling within
    /// `PERIOD`), or with no reset time. Ties are made common: equal times, equal percents, and a
    /// wobble of exactly none or `PERIOD`.
    fn any_reading() -> impl Strategy<Value = Reading> {
        let used = prop_oneof![
            2 => prop::sample::select(vec![0.0, 25.0, 50.0, 99.9]),
            1 => (0u32..=1000).prop_map(|t| f64::from(t) / 10.0),
        ];
        let wobble = prop_oneof![2 => prop::sample::select(vec![0, PERIOD]), 1 => 0..=PERIOD];
        let window = (
            prop::sample::select(vec![FIVE_HOURS, WEEK]),
            prop::option::weighted(0.85, (0..3i64, wobble)),
            used,
        )
            .prop_map(|(minutes, period, used)| Window {
                minutes,
                resets_at: period.map(|(p, wobble)| NOW + 86400 * (p + 1) + wobble),
                used,
            });
        let at = prop_oneof![
            3 => prop::sample::select(vec![NOW - 60, NOW, NOW + 3600]),
            1 => NOW - 3600..NOW + 60,
        ];
        (prop::sample::select(vec!["Claude", "Codex"]), at, prop::collection::vec(window, 1..=3))
            .prop_map(|(cli, at, windows)| Reading {
                at,
                cli: cli.into(),
                windows,
                ..Reading::default()
            })
    }

    /// The period a fact's reset is in, as `any_reading` makes them.
    fn period(reset: i64) -> i64 {
        (reset - NOW) / 86400
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Any readings, in any order and with any given again, give the same facts.
        #[test]
        fn the_facts_are_the_same_in_any_order_and_with_repeats(
            readings in prop::collection::vec(any_reading(), 0..8),
            seed in any::<u64>(),
            repeats in prop::collection::vec(any::<prop::sample::Index>(), 0..4),
        ) {
            let once: Vec<&Reading> = readings.iter().collect();
            let mut shuffled = once.clone();
            for i in (1..shuffled.len()).rev() {
                let n = u64::try_from(i).unwrap() + 1;
                let j = usize::try_from(seed.rotate_left(u32::try_from(i).unwrap()) % n).unwrap();
                shuffled.swap(i, j);
            }
            if !readings.is_empty() {
                shuffled.extend(repeats.iter().map(|i| &readings[i.index(readings.len())]));
            }
            let all = facts(&once);
            prop_assert_eq!(&all, &facts(&shuffled));
            for now in [NOW, NOW + 3600, NOW + 86400 * 2] {
                prop_assert_eq!(long(&all, now), long(&facts(&shuffled), now));
            }
        }

        /// Merged at clocks that step ahead and back, the readings give the same numbers, once
        /// the clock has passed every reading's date, as merged at one clock: the clock decides
        /// only ages and expiry.
        #[test]
        fn the_number_doesnt_depend_on_the_clock_it_was_merged_at(
            readings in prop::collection::vec(any_reading(), 1..8),
            clocks in prop::collection::vec(
                prop_oneof![
                    3 => prop::sample::select(vec![NOW - 7200, NOW, NOW + FUTURE, NOW + 7200]),
                    1 => NOW - 86400..NOW + 86400,
                ],
                8,
            ),
        ) {
            let past = readings.iter().map(|r| r.at).max().unwrap() + FUTURE + 1;
            let mut stepping = Facts::default();
            let mut fixed = Facts::default();
            for (r, clock) in readings.iter().zip(&clocks) {
                stepping.fold(r, *clock);
                fixed.fold(r, past);
            }
            // The numbers alone: the age in brackets can differ.
            let numbers = |all: &Facts| {
                long(all, past).map(|l| {
                    l.split(" (").map(|p| p.split_once(')').map_or(p, |(_, rest)| rest)).collect::<String>()
                })
            };
            prop_assert_eq!(numbers(&stepping), numbers(&fixed));
        }

        /// As readings are merged in, a period's percent never goes down, and a later period
        /// always replaces an earlier one.
        #[test]
        fn a_periods_percent_never_falls_and_later_periods_replace(
            readings in prop::collection::vec(any_reading(), 1..8),
        ) {
            let mut all = Facts::default();
            for r in &readings {
                let before = all.0.clone();
                all.fold(r, NOW);
                for (key, slot) in &all.0 {
                    let (Some(f), Some(b)) = (&slot.reset, before.get(key).and_then(|s| s.reset.as_ref()))
                    else { continue };
                    prop_assert!(period(f.resets_at) >= period(b.resets_at), "{b:?} became {f:?}");
                    if period(f.resets_at) == period(b.resets_at) {
                        prop_assert!(f.used >= b.used, "{b:?} became {f:?}");
                        prop_assert!(f.at >= b.at && f.dated >= b.dated);
                    }
                }
                for w in &r.windows {
                    let slot = &all.0[&(r.cli.clone(), w.minutes)];
                    if let Some(reset) = w.resets_at {
                        let f = slot.reset.as_ref().expect("a window with a reset is kept");
                        prop_assert!(period(f.resets_at) >= period(reset));
                        if period(f.resets_at) == period(reset) {
                            prop_assert!(f.used >= w.used);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_older_codex_reading_doesnt_replace_a_newer_one() {
        // As when a session's resume reads its file and a turn's hook saves first. Dated by the
        // real clock, which `save` compares with.
        let status = store::scratch::dir().join("limits-order/acme/ENG-52.json");
        let now = util::now();
        let w = |used: f64| vec![Window { minutes: WEEK, resets_at: Some(now + 86400), used }];
        let newer = codex(now, w(5.0));
        save(&status, newer.clone()).unwrap();
        save(&status, codex(now - 600, w(4.0))).unwrap();
        assert_eq!(read(&file(&status)), Some(newer));
        let later = codex(now + 1, w(6.0));
        save(&status, later.clone()).unwrap();
        assert_eq!(read(&file(&status)), Some(later));
        // Another CLI's reading isn't compared with it, either way round: one session runs one
        // CLI at a time.
        let claude = claude(now - 600, w(30.0));
        save(&status, claude.clone()).unwrap();
        assert_eq!(read(&file(&status)), Some(claude));
        let older = codex(now - 1200, w(4.0));
        save(&status, older.clone()).unwrap();
        assert_eq!(read(&file(&status)), Some(older));
    }

    #[test]
    fn a_codex_reading_from_a_clock_since_put_back_doesnt_hold_the_next() {
        // A hook saved a reading while the clock was two hours ahead; the clock is put right, and
        // the session's next reading is dated before it: it's saved, as the newest there is.
        let status = store::scratch::dir().join("limits-clock/acme/ENG-52.json");
        let now = util::now();
        let at = |at: i64, used: f64| {
            let w = Window { minutes: WEEK, resets_at: Some(now + 86400), used };
            Reading { at, ..codex(0, vec![w]) }
        };
        let ahead = at(now + 7200, 5.0);
        save(&status, ahead).unwrap();
        let next = at(now, 6.0);
        save(&status, next.clone()).unwrap();
        assert_eq!(read(&file(&status)), Some(next));
        // A few seconds ahead is the same clock: the older reading still keeps it.
        let soon = at(now + 3, 7.0);
        save(&status, soon.clone()).unwrap();
        save(&status, at(now, 6.0)).unwrap();
        assert_eq!(read(&file(&status)), Some(soon));
    }

    #[test]
    fn a_saved_codex_reading_keeps_its_place_up_to_a_few_seconds_after_the_clock() {
        let w = vec![week(5.0, 86400)];
        let saved = |at: i64| codex(at, w.clone());
        let older = codex(NOW - 600, vec![week(4.0, 86400)]);
        // Dated up to `FUTURE` after now is the same clock: kept over an older reading.
        assert_eq!(confirmed(Some(&saved(NOW + FUTURE)), older.clone(), NOW), saved(NOW + FUTURE));
        // A second more is a clock since put back: the reading coming in is saved.
        assert_eq!(confirmed(Some(&saved(NOW + FUTURE + 1)), older.clone(), NOW), older);
        // One of the same date goes through: it's the latest line, or the same one.
        let same = codex(NOW, vec![week(6.0, 86400)]);
        assert_eq!(confirmed(Some(&saved(NOW)), same.clone(), NOW), same);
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
    fn the_line_says_each_window_its_percent_and_its_age() {
        let five =
            Window { minutes: FIVE_HOURS, resets_at: Some(NOW + 3 * 3600 + 20 * 60), used: 40.4 };
        let both = [claude(NOW, vec![five.clone(), week(25.0, 2 * 86400 + 4 * 3600)])];
        // Always named; the windows only when there are two.
        assert_eq!(line_of(&both, NOW, 200, None).unwrap(), "Claude: 5h 40.4%, week 25%");
        assert_eq!(line_of(&both, NOW, 26, None).unwrap(), "Claude: 5h 40.4%, week 25%");
        assert_eq!(line_of(&both, NOW, 25, None), None);
        // A window past its reset is left out: its percent is the last window's.
        assert_eq!(line_of(&both, NOW + 4 * 3600, 200, None).unwrap(), "Claude: 25% (4h ago)");
        assert_eq!(line_of(&both, NOW + 3 * 86400, 200, None), None);
        // At the very second it resets, too.
        let at_reset = NOW + 3 * 3600 + 20 * 60;
        assert_eq!(line_of(&both, at_reset, 200, None).unwrap(), "Claude: 25% (3h ago)");
        // Old once it's over a quarter of an hour since a response brought it.
        let one = [claude(NOW, vec![week(25.0, 86400)])];
        assert_eq!(line_of(&one, NOW + 900, 200, None).unwrap(), "Claude: 25%");
        assert_eq!(line_of(&one, NOW + 901, 200, None).unwrap(), "Claude: 25% (15m ago)");
        // The reset shows near the limit only, for the window that's near it.
        let near = |used: f64| [claude(NOW, vec![week(used, 3 * 3600)])];
        assert_eq!(line_of(&near(89.9), NOW, 200, None).unwrap(), "Claude: 89.9%");
        assert_eq!(line_of(&near(90.0), NOW, 200, None).unwrap(), "Claude: 90% (resets in 3h)");
        // By the percent as shown: what shows as 90% has its reset.
        let hair = line_of(&near(89.999_999_95), NOW, 200, None).unwrap();
        assert_eq!(hair, "Claude: 90% (resets in 3h)");
        let both_near = [claude(
            NOW,
            vec![
                Window { used: 95.0, resets_at: Some(NOW + 5400), ..five.clone() },
                week(40.0, 86400),
            ],
        )];
        assert_eq!(
            line_of(&both_near, NOW + 1200, 200, None).unwrap(),
            "Claude: 5h 95% (resets in 1h 10m), week 40% (20m ago)"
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
            line_of(&odd, NOW, 200, None).unwrap(),
            "Codex: 90m 104%, 1d <0.1%, 30d 99.9% (resets in 2m)"
        );
        // A window with no reset time says nothing once it's older than the window.
        assert_eq!(line_of(&odd, NOW + 90 * 60 - 1, 200, None).unwrap(), "Codex: 104% (1h ago)");
        assert_eq!(line_of(&odd, NOW + 90 * 60, 200, None), None);
        let tiny = [codex(NOW - 1000, vec![week(0.04, 86400)])];
        assert_eq!(line_of(&tiny, NOW, 22, None).unwrap(), "Codex: <0.1% (16m ago)");
        assert_eq!(line_of(&tiny, NOW, 21, None), None);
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

    #[test]
    fn the_selected_sessions_cli_says_it_has_no_reading_beside_anothers() {
        let (cl, cx) = (Some(Cli::Claude), Some(Cli::Codex));
        let claude_only = [claude(NOW, vec![week(28.0, 86400)])];
        let codex_only = [codex(NOW, vec![week(1.0, 86400)])];
        // Beside another CLI's number, whichever way round.
        assert_eq!(
            line_of(&claude_only, NOW, 200, cx).unwrap(),
            "Claude: 28% · Codex: no reading yet"
        );
        assert_eq!(
            line_of(&codex_only, NOW, 200, cl).unwrap(),
            "Claude: no reading yet · Codex: 1%"
        );
        // Not for a CLI that isn't the selected session's, nor with nothing else on the line.
        assert_eq!(line_of(&claude_only, NOW, 200, cl).unwrap(), "Claude: 28%");
        assert_eq!(line_of(&claude_only, NOW, 200, None).unwrap(), "Claude: 28%");
        assert_eq!(line_of(&[], NOW, 200, cx), None);
        // Nor once the CLI has a number. Short of room, the selected session's CLI alone.
        let both = [claude_only[0].clone(), codex_only[0].clone()];
        assert_eq!(line_of(&both, NOW, 200, cx).unwrap(), "Claude: 28% · Codex: 1%");
        assert_eq!(line_of(&both, NOW, 23, None).unwrap(), "Claude: 28% · Codex: 1%");
        assert_eq!(line_of(&both, NOW, 22, cx).unwrap(), "Codex: 1%");
        assert_eq!(line_of(&both, NOW, 22, cl).unwrap(), "Claude: 28%");
        assert_eq!(line_of(&both, NOW, 22, None), None);
        assert_eq!(line_of(&both, NOW, 10, cl), None);
        // A placeholder alone has no number beside it to be misread: nothing.
        assert_eq!(
            line_of(&claude_only, NOW, 35, cx).unwrap(),
            "Claude: 28% · Codex: no reading yet"
        );
        assert_eq!(line_of(&claude_only, NOW, 34, cx), None);
        // A reading a resumed session last held, days old: its age while its window lasts, and
        // no reading once the window has reset.
        let resumed = [claude_only[0].clone(), codex(NOW - 3 * 86400, vec![week(1.0, 3600)])];
        assert_eq!(line_of(&resumed, NOW, 200, cx).unwrap(), "Claude: 28% · Codex: 1% (3d ago)");
        assert_eq!(
            line_of(&resumed, NOW + 7200, 200, cx).unwrap(),
            "Claude: 28% (2h ago) · Codex: no reading yet"
        );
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
                let codex = facts(&[&r]).line(1791540000, 400, None);
                prop_assert!(codex.is_some_and(|l| l.starts_with("Codex: ")));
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
                if let Some(l) = facts(&[&r]).line(now, room, None) {
                    prop_assert!(util::width(&l) <= room, "{l}");
                }
            }
        }
    }
}
