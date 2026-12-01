//! An estimate of what the month's Claude sessions cost, for a login that reports no usage limits
//! (`limits`) and has a monthly spending cap instead: the footer shows the spend as a share of a
//! cap the user enters.
//!
//! Claude Code gives a status line command what its session has cost so far
//! (`cost.total_cost_usd`: its own estimate at list prices, subagents included). `taskman
//! statusline` notes it in a record beside the session's status file (`save`); the TUI merges
//! every record into one ledger (`Total`), kept in `spend.json` in the state folder. See "Spend
//! against a cap" in docs/design.md.
//!
//! A session's cost isn't one counter: a resumed conversation comes back at the cost it had, at
//! an older one or at zero, and a fork starts at its source's. One start of Claude Code on one
//! conversation is (`key`). So the ledger keeps, for each, where its cost started and how far it
//! had risen by each quarter hour (`Counter`), and merging takes the lower start and the higher
//! rise: the same in any order, in any grouping, and however often a record is read. No clock
//! is in the merge; the month is applied when the amount is asked for (`Period`).
//!
//! The records are text another process wrote, maybe another version's: anything odd in one is
//! passed over, never a wrong amount. They hold numbers only: a counter's key is a hash.

use crate::status_file::write_whole;
use crate::store::{self, Cli};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What a reading is dated to, in seconds: a quarter of an hour. Every time zone's midnight
/// falls on one, so a month's start splits the readings exactly.
const QUARTER: i64 = 900;

/// How far back a counter's marks are kept, in quarter hours: 62 days, the current period and
/// the one before. A period's start is never further back than its own length.
const KEEP: i64 = 62 * 24 * 4;

/// The most an amount can be, in millionths of a dollar: a billion dollars. More is no amount.
const MOST: u64 = 1_000_000_000_000_000;

/// The latest a reading can be dated: the year 3000. A time past it isn't one.
const LATEST: i64 = 32_503_680_000;

/// The format of `spend.json` this build writes, and the newest it reads (`store::FORMAT`'s
/// rule: a new key doesn't raise it, a change older builds would misread does).
const FORMAT: u64 = 1;

/// The quarter hour `at` is in. None for a time that can't be a reading's.
fn quarter(at: i64) -> Option<i64> {
    (0..=LATEST).contains(&at).then_some(at / QUARTER)
}

/// Dollars as millionths of one. None for what can't be an amount.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the cast is of a whole number from 0 to `MOST`, which a u64 holds exactly"
)]
pub fn micros(usd: f64) -> Option<u64> {
    let micros = (usd * 1e6).round();
    (0.0..=1e15).contains(&micros).then_some(micros as u64)
}

/// Millionths of a dollar as dollars.
#[expect(
    clippy::cast_precision_loss,
    reason = "an amount is at most `MOST`, under the 2^53 an f64 holds exactly"
)]
pub fn usd(micros: u64) -> f64 {
    micros.min(MOST) as f64 / 1e6
}

/// An amount as the user types one, in millionths of a dollar: digits, with one or two more
/// after a point or none, and a `$` before them or not. None for anything else: a guess at
/// "1,200" or "1.200,50" could be a thousand times off.
pub fn dollars(text: &str) -> Option<u64> {
    let text = text.trim();
    let text = text.strip_prefix('$').unwrap_or(text).trim_start();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (whole, cents) = match text.split_once('.') {
        Some((whole, cents)) if digits(cents) && cents.len() <= 2 => (whole, cents),
        Some(_) => return None,
        None => (text, ""),
    };
    if !digits(whole) || whole.len() > 10 {
        return None;
    }
    let cents: u64 = format!("{cents:0<2}").parse().ok()?;
    let whole: u64 = whole.parse().ok()?;
    Some(whole * 1_000_000 + cents * 10_000).filter(|m| *m <= MOST)
}

/// An amount in dollars and cents, to the nearest cent, as `dollars` reads one.
pub fn in_dollars(micros: u64) -> String {
    let cents = micros.saturating_add(5_000) / 10_000;
    format!("{}.{:02}", cents / 100, cents % 100)
}

/// One counter: what one conversation cost in one start of Claude Code, from every reading of
/// it. Within one start a conversation's cost only grows (seen with Claude Code 2.1.333, across
/// a compaction too), and each start's status line runs once before its first response, so the
/// least it was seen at is where it started: zero, or what Claude Code restored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counter {
    /// The least it was seen at, in millionths of a dollar: no more than any mark.
    base: u64,
    /// The most it was seen at in the readings dated in each quarter hour (`quarter`), kept only
    /// where that's more than every earlier one: a quarter hour that isn't higher says nothing.
    marks: BTreeMap<i64, u64>,
}

impl Counter {
    /// As one reading leaves it: `cost` seen in quarter hour `at`.
    fn seen(at: i64, cost: u64) -> Counter {
        Counter { base: cost, marks: BTreeMap::from([(at, cost)]) }
    }

    /// Merges `other`'s readings in: the lower start, and in each quarter hour the higher cost.
    fn merge(&mut self, other: &Counter) {
        self.base = self.base.min(other.base);
        for (at, cost) in &other.marks {
            let mark = self.marks.entry(*at).or_insert(*cost);
            *mark = (*mark).max(*cost);
        }
        self.settle();
    }

    /// Puts it in the one form its readings have: the start no more than any mark, and only the
    /// marks that rise. Two counters that say the same of every time are then equal.
    fn settle(&mut self) {
        if let Some(least) = self.marks.values().min() {
            self.base = self.base.min(*least);
        }
        let mut high = None;
        // In the order of their quarter hours, as a `BTreeMap` keeps them.
        self.marks.retain(|_, cost| {
            let rises = high.is_none_or(|h| *cost > h);
            if rises {
                high = Some(*cost);
            }
            rises
        });
    }

    /// What it had reached before quarter hour `at`: its start, with no reading before.
    fn before(&self, at: i64) -> u64 {
        self.marks.range(..at).next_back().map_or(self.base, |(_, cost)| *cost)
    }

    /// How far it rose from quarter hour `at` on.
    fn since(&self, at: i64) -> u64 {
        let top = self.marks.values().next_back().copied().unwrap_or(self.base);
        top.saturating_sub(self.before(at))
    }

    /// Drops the marks before quarter hour `horizon`, but for the last of them, which says what
    /// the counter had reached by then: `since` any time from the horizon on is unchanged.
    fn prune(&mut self, horizon: i64) {
        if let Some((&last, _)) = self.marks.range(..horizon).next_back() {
            self.marks = self.marks.split_off(&last);
        }
    }
}

/// The counter of conversation `session` (the status line's `session_id`) in start `launch` of
/// its session (`app::launch_id`): a hash of the two, so a record holds no text of the CLI's.
pub fn key(launch: &str, session: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(launch.as_bytes());
    // Not in a start's id, so two pairs can't run together into the same bytes.
    hash.update([0]);
    hash.update(session.as_bytes());
    hash.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `key` is one `key` makes.
fn is_key(key: &str) -> bool {
    key.len() == 16 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Counters by key: what a session's record holds of its own, and the TUI's of every session's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ledger(BTreeMap<String, Counter>);

impl Ledger {
    /// Notes a reading: counter `key` was at `cost` at time `at`. One that can't be a reading
    /// is passed over.
    pub fn note(&mut self, key: &str, at: i64, cost: u64) {
        let Some(at) = quarter(at).filter(|_| cost <= MOST && is_key(key)) else { return };
        let seen = Counter::seen(at, cost);
        match self.0.get_mut(key) {
            Some(counter) => counter.merge(&seen),
            None => {
                self.0.insert(key.into(), seen);
            }
        }
    }

    /// Merges `other` in, counter by counter. Commutative, associative and idempotent: the
    /// ledger is the same whatever order records are read in, and reading one twice, or a
    /// record and a ledger it was already merged into, changes nothing.
    pub fn merge(&mut self, other: &Ledger) {
        for (key, theirs) in &other.0 {
            match self.0.get_mut(key) {
                Some(ours) => ours.merge(theirs),
                None => {
                    self.0.insert(key.clone(), theirs.clone());
                }
            }
        }
    }

    /// What every counter rose by since time `at`, in millionths of a dollar: for each, the most
    /// it reached, less what it had reached before the quarter hour `at` is in.
    pub fn since(&self, at: i64) -> u64 {
        let at = at.clamp(0, LATEST) / QUARTER;
        self.0.values().fold(0u64, |sum, c| sum.saturating_add(c.since(at)))
    }

    /// Drops what no period can need at `now`: each counter's marks older than `KEEP` but for
    /// the last (`Counter::prune`), and a counter with no mark newer than that, which rose by
    /// nothing since. `since` any time within `KEEP` of `now` is unchanged, so this never
    /// changes the amount shown; it's a step of its own, when a ledger is written, not part of
    /// the merge. By the clock rather than the ledger's newest reading: one reading dated far
    /// ahead would otherwise fold every other counter's marks away for as long as it stayed.
    pub fn prune(&mut self, now: i64) {
        let horizon = now.clamp(0, LATEST) / QUARTER - KEEP;
        self.0.retain(|_, counter| {
            counter.prune(horizon);
            counter.marks.keys().next_back().is_some_and(|newest| *newest >= horizon)
        });
    }

    /// The ledger under `counters` in a record or the saved file, as `json` wrote it. Anything
    /// that can't be a counter, a mark or an amount is passed over.
    fn parse(counters: Option<&Value>) -> Ledger {
        let mut all = BTreeMap::new();
        for (key, c) in counters.and_then(Value::as_object).into_iter().flatten() {
            let Some(base) = c.get("base").and_then(Value::as_u64).filter(|b| *b <= MOST) else {
                continue;
            };
            let mut counter = Counter { base, marks: BTreeMap::new() };
            for mark in c.get("marks").and_then(Value::as_array).into_iter().flatten() {
                let at = mark.get(0).and_then(Value::as_i64);
                let cost = mark.get(1).and_then(Value::as_u64);
                if let (Some(at), Some(cost)) = (at, cost)
                    && (0..=LATEST / QUARTER).contains(&at)
                    && cost <= MOST
                {
                    let mark = counter.marks.entry(at).or_insert(cost);
                    *mark = (*mark).max(cost);
                }
            }
            // A counter with no mark has no date and rose by nothing.
            if is_key(key) && !counter.marks.is_empty() {
                counter.settle();
                all.insert(key.clone(), counter);
            }
        }
        Ledger(all)
    }

    fn json(&self) -> Value {
        let counters: Map<String, Value> = (self.0.iter())
            .map(|(key, c)| {
                let marks: Vec<Value> =
                    c.marks.iter().map(|(at, cost)| json!([at, cost])).collect();
                (key.clone(), json!({ "base": c.base, "marks": marks }))
            })
            .collect();
        Value::Object(counters)
    }
}

/// What Claude Code's status line `input` says of its session's cost: the conversation's id and
/// `cost.total_cost_usd` in millionths of a dollar. None when either is missing or can't be one.
/// The input needs no usage limits in it: a login that reports none still has these.
pub fn reading(input: &str) -> Option<(String, u64)> {
    let v: Value = serde_json::from_str(input).ok()?;
    let session = v.get("session_id")?.as_str().filter(|s| !s.is_empty() && s.len() <= 256)?;
    let cost = micros(v.get("cost")?.get("total_cost_usd")?.as_f64()?)?;
    Some((session.to_string(), cost))
}

/// Where the session whose status file is `status` keeps what its conversations cost.
pub fn file(status: &Path) -> PathBuf {
    status.with_extension("spend")
}

/// The ledger in a record's `text`. None when it isn't a JSON object.
fn parse_record(text: &str) -> Option<Ledger> {
    let v @ Value::Object(_) = serde_json::from_str::<Value>(text).ok()? else { return None };
    Some(Ledger::parse(v.get("counters")))
}

/// The record at `path`, if there's one to read.
pub fn read(path: &Path) -> Option<Ledger> {
    parse_record(&std::fs::read_to_string(path).ok()?)
}

/// Notes in the record of the session whose status file is `status` that conversation
/// `session`, in start `launch` of it, was at `cost` at `now`. The record is the session's own
/// (only its status line writes it), read, merged and written whole; a reading that changes
/// nothing isn't written, so an idle session's timer leaves the file alone and the TUI doesn't
/// read it again.
pub fn save(
    status: &Path,
    launch: &str,
    session: &str,
    cost: u64,
    now: i64,
) -> std::io::Result<()> {
    let path = file(status);
    let before = read(&path).unwrap_or_default();
    let mut after = before.clone();
    after.note(&key(launch, session), now, cost);
    after.prune(now);
    if after == before {
        return Ok(());
    }
    write_whole(&path, &json!({ "counters": after.json() }).to_string())
}

/// The records under `status_dir` (a folder for each project) that aren't in `owned`, the
/// listed tickets': left by a save that failed, or written by a session's last status line run
/// after its ticket's files went.
pub fn strays(status_dir: &Path, owned: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let files = |dir: &Path| {
        std::fs::read_dir(dir).into_iter().flatten().flatten().collect::<Vec<std::fs::DirEntry>>()
    };
    let mut found = Vec::new();
    for project in files(status_dir) {
        if !project.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        for record in files(&project.path()) {
            let path = record.path();
            let ours = path.extension().is_some_and(|e| e == "spend");
            if ours && record.file_type().is_ok_and(|t| t.is_file()) && !owned.contains(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A date: year, month from 1, day from 1.
type Date = (i32, u32, u32);

fn days_in(year: i32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// The dates the period that `today` is in starts and ends on, the cap resetting on `day` of
/// each month: on the last day of a month that has no such day, as a billing day usually goes.
fn span(today: Date, day: u32) -> (Date, Date) {
    let (year, month, date) = today;
    let reset = |(year, month): (i32, u32)| (year, month, day.clamp(1, days_in(year, month)));
    let next = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    let last = if month == 1 { (year - 1, 12) } else { (year, month - 1) };
    let this = reset((year, month));
    if date >= this.2 { (this, reset(next)) } else { (reset(last), this) }
}

/// The local date at time `at`, by the system's time zone. The one place, with
/// `local_midnight`, that taskman asks for local time: only the TUI does, for the cap's month.
fn local_date(at: i64) -> Option<Date> {
    let at = libc::time_t::try_from(at).ok()?;
    // SAFETY: `tm` is integers, and a pointer where it has the zone's name: all zeros is one.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both point at values of this frame; `localtime_r` writes its answer into `tm`
    // and keeps neither.
    if unsafe { libc::localtime_r(&at, &mut tm) }.is_null() {
        return None;
    }
    let year = tm.tm_year.checked_add(1900)?;
    Some((year, u32::try_from(tm.tm_mon + 1).ok()?, u32::try_from(tm.tm_mday).ok()?))
}

/// When `date` starts, local time, in seconds since the epoch: on a night the clocks change at
/// midnight, the first moment of the day there is.
#[expect(
    clippy::useless_conversion,
    reason = "`time_t` is an i64 on the targets built today, and not on every one"
)]
fn local_midnight((year, month, day): Date) -> Option<i64> {
    // SAFETY: as in `local_date`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = year.checked_sub(1900)?;
    tm.tm_mon = i32::try_from(month).ok()? - 1;
    tm.tm_mday = i32::try_from(day).ok()?;
    // The system works out whether daylight saving is on.
    tm.tm_isdst = -1;
    // SAFETY: `tm` is this frame's; `mktime` reads it and writes it back normalised.
    let at = unsafe { libc::mktime(&mut tm) };
    (at != -1).then(|| i64::try_from(at).ok()).flatten()
}

/// The cap's period that a time is in: from the reset day's local midnight to the next one's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period {
    /// When it started, in seconds since the epoch.
    pub start: i64,
    /// When the next one starts.
    pub end: i64,
    /// The date it started on, as year, month and day in one number (20261201): what a
    /// correction is kept by, so a changed time zone doesn't drop it and a changed reset day
    /// does.
    pub date: u32,
}

impl Period {
    /// The period `now` is in, the cap resetting on `day` of the month (1 to 31, whatever it
    /// holds). None when the system can't say the local date.
    pub fn at(now: i64, day: u8) -> Option<Period> {
        let (from, to) = span(local_date(now)?, u32::from(day.clamp(1, 31)));
        let (start, end) = (local_midnight(from)?, local_midnight(to)?);
        let date = u32::try_from(from.0).ok()?.checked_mul(10_000)? + from.1 * 100 + from.2;
        (start < end).then_some(Period { start, end, date })
    }
}

/// A reset day whose periods start and end two weeks from `now`, for tests that note a cost now
/// and read the month's spend a moment later: on any day they run, no reading is at a period's
/// edge.
#[cfg(test)]
pub fn day_away(now: i64) -> u8 {
    let (_, _, day) = local_date(now + 14 * 86_400).unwrap();
    u8::try_from(day).unwrap()
}

/// The spend as the footer shows it: a share of the cap, and when the cap resets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    /// The CLI whose sessions' cost it is.
    pub cli: Cli,
    /// Percent of the cap spent; past 100 over the cap.
    pub used: f64,
    pub resets_at: i64,
}

/// "Spent so far" as the user set it from `/usage`: what to add to the ledger's own count of
/// the period it was set in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Correction {
    /// The period's start date (`Period::date`).
    period: u32,
    /// What the user said was spent, less what the ledger counted then, in millionths.
    by: i64,
}

/// The TUI's ledger: every session's record merged, and the correction by hand. Saved as
/// `spend.json` in the state folder, by the TUI alone (one runs per state folder), when a
/// ticket's files are about to go and when the user corrects it; every session's record is read
/// again at each start, so nothing else needs saving.
#[derive(Debug, Default)]
pub struct Total {
    ledger: Ledger,
    correction: Option<Correction>,
    /// The saved file's top-level keys this build doesn't know, written back (`store::Extra`).
    extra: Map<String, Value>,
    /// Why the saved file is never written: it's there, and this build couldn't read it (not
    /// JSON, or a newer format). It's left as it is, for the taskman that can.
    blocked: Option<String>,
}

impl Total {
    fn path() -> PathBuf {
        store::state_dir().join("spend.json")
    }

    /// The saved ledger. Only a missing file is an empty one: one that can't be read leaves
    /// the ledger empty and unsaved (`unreadable`), so nothing is written over it.
    pub fn load() -> Total {
        let path = Total::path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Total::default(),
            Err(e) => return Total::unread(&path, &e.to_string()),
        };
        match Total::parse(&text) {
            Ok(total) => total,
            Err(why) => Total::unread(&path, &why),
        }
    }

    fn unread(path: &Path, why: &str) -> Total {
        let blocked = format!(
            "Couldn't read {}: {why}; the spend estimate counts from the sessions' records only and isn't saved. Run the taskman that wrote the file, or remove it",
            store::tilde(path)
        );
        Total { blocked: Some(blocked), ..Total::default() }
    }

    fn parse(text: &str) -> Result<Total, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let Value::Object(mut all) = v else { return Err("it isn't a JSON object".into()) };
        if let Some(format) = all.get("format").and_then(Value::as_u64).filter(|f| *f > FORMAT) {
            return Err(format!(
                "it's in format {format}, and this taskman reads format {FORMAT} and older"
            ));
        }
        let ledger = Ledger::parse(all.get("counters"));
        let correction = all.get("correction").and_then(|c| {
            let period = u32::try_from(c.get("period")?.as_u64()?).ok()?;
            let by = c.get("by")?.as_i64()?;
            (by.unsigned_abs() <= MOST).then_some(Correction { period, by })
        });
        for known in ["format", "counters", "correction"] {
            all.remove(known);
        }
        Ok(Total { ledger, correction, extra: all, blocked: None })
    }

    /// Why the saved ledger couldn't be read, to say once.
    pub fn unreadable(&self) -> Option<&str> {
        self.blocked.as_deref()
    }

    fn text(&self) -> String {
        let mut all = self.extra.clone();
        all.insert("format".into(), json!(FORMAT));
        all.insert("counters".into(), self.ledger.json());
        if let Some(c) = self.correction {
            all.insert("correction".into(), json!({ "period": c.period, "by": c.by }));
        }
        Value::Object(all).to_string()
    }

    /// Saves the ledger, pruned as of `now` (`Ledger::prune`). Err with why, also for a saved
    /// file this build couldn't read, which is never written over.
    pub fn save(&mut self, now: i64) -> Result<(), String> {
        if let Some(why) = &self.blocked {
            return Err(why.clone());
        }
        self.ledger.prune(now);
        let path = Total::path();
        store::write_atomic(&path, self.text().as_bytes()).map_err(|e| {
            format!(
                "Couldn't save {}: {e}; a correction to what's spent is kept only until taskman quits",
                store::tilde(&path)
            )
        })
    }

    /// Merges a session's record in.
    pub fn fold(&mut self, record: &Ledger) {
        self.ledger.merge(record);
    }

    /// What was spent in `period`, in millionths of a dollar: what the counters rose by since
    /// its start, and the correction when it's of this period.
    pub fn spent(&self, period: &Period) -> u64 {
        let counted = self.ledger.since(period.start);
        match self.correction.filter(|c| c.period == period.date) {
            Some(c) if c.by < 0 => counted.saturating_sub(c.by.unsigned_abs()),
            Some(c) => counted.saturating_add(c.by.unsigned_abs()),
            None => counted,
        }
    }

    /// Sets what was spent in `period` so far to `to`, as `/usage` says it, and counts on from
    /// there. Kept as the difference from the ledger's count now, so every reading merged later
    /// adds to it, whatever its order.
    pub fn correct(&mut self, period: &Period, to: u64) {
        let counted = i64::try_from(self.ledger.since(period.start)).unwrap_or(i64::MAX);
        let to = i64::try_from(to.min(MOST)).unwrap_or(i64::MAX);
        self.correction = Some(Correction { period: period.date, by: to.saturating_sub(counted) });
    }

    /// Goes back to what the ledger counted. Whether there was a correction to drop.
    pub fn uncorrect(&mut self) -> bool {
        self.correction.take().is_some()
    }

    /// Whether a correction is in force in `period`.
    pub fn corrected(&self, period: &Period) -> bool {
        self.correction.is_some_and(|c| c.period == period.date)
    }

    /// The spend of `cli`'s sessions in `period` as a share of `cap`, in millionths of a dollar
    /// and above zero. Only one CLI reports what a session cost (`Cli::reports_cost`), so the
    /// ledger is all that one's.
    pub fn estimate(&self, cli: Cli, cap: u64, period: &Period) -> Estimate {
        // Times a hundred first: a whole percent then comes out whole.
        let used = usd(self.spent(period)) * 100.0 / usd(cap.max(1));
        Estimate { cli, used, resets_at: period.end }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A quarter hour well inside what a reading can be dated to.
    const Q: i64 = 2_000_000;

    fn at(q: i64) -> i64 {
        q * QUARTER
    }

    /// One reading: a counter, the quarter hour it's dated in, the cost in millionths.
    type Seen = (u8, i64, u64);

    fn name(counter: u8) -> String {
        key("41-7", &counter.to_string())
    }

    fn ledger(readings: &[Seen]) -> Ledger {
        let mut all = Ledger::default();
        for (counter, q, cost) in readings {
            all.note(&name(*counter), at(*q), *cost);
        }
        all
    }

    fn merged(parts: &[&Ledger]) -> Ledger {
        let mut all = Ledger::default();
        for part in parts {
            all.merge(part);
        }
        all
    }

    /// Readings of a few counters over a few days of quarter hours.
    fn readings() -> impl Strategy<Value = Vec<Seen>> {
        prop::collection::vec((0u8..4, Q..Q + 400, 0u64..50_000_000), 0..40)
    }

    /// Readings of counters as they really go: each only grows as time passes.
    fn growing() -> impl Strategy<Value = Vec<Seen>> {
        let steps = prop::collection::vec((0i64..60, 0u64..9_000_000), 0..12);
        prop::collection::vec((Q..Q + 100, 0u64..9_000_000, steps), 0..4).prop_map(|counters| {
            let mut all = Vec::new();
            for (n, (start, begins, steps)) in counters.into_iter().enumerate() {
                let (mut q, mut cost) = (start, begins);
                all.push((u8::try_from(n).unwrap(), q, cost));
                for (later, more) in steps {
                    q += later;
                    cost += more;
                    all.push((u8::try_from(n).unwrap(), q, cost));
                }
            }
            all
        })
    }

    /// `ledger` pruned as of quarter hour `now`.
    fn pruned(ledger: &Ledger, now: i64) -> Ledger {
        let mut ledger = ledger.clone();
        ledger.prune(at(now));
        ledger
    }

    /// What a counter's readings say it rose by from quarter hour `from` on, worked out the
    /// slow way: the most it was seen at, less the most seen before `from`, or the least seen
    /// at all with none before.
    fn rose(readings: &[Seen], counter: u8, from: i64) -> u64 {
        let own = || readings.iter().filter(|r| r.0 == counter);
        let Some(top) = own().map(|r| r.2).max() else { return 0 };
        let before = own().filter(|r| r.1 < from).map(|r| r.2).max();
        top - before.unwrap_or_else(|| own().map(|r| r.2).min().unwrap())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// The merge's three laws, which make the ledger the same whatever order records are
        /// read in, however they're grouped, and however often one is read.
        #[test]
        fn merging_is_commutative_associative_and_idempotent(
            a in readings(), b in readings(), c in readings(),
        ) {
            let (a, b, c) = (ledger(&a), ledger(&b), ledger(&c));
            prop_assert_eq!(merged(&[&a, &b]), merged(&[&b, &a]));
            prop_assert_eq!(
                merged(&[&merged(&[&a, &b]), &c]),
                merged(&[&a, &merged(&[&b, &c])])
            );
            prop_assert_eq!(merged(&[&a, &a]), a.clone());
            prop_assert_eq!(merged(&[&a, &b, &a, &b]), merged(&[&a, &b]));
        }

        /// Readings in any order, some given again, one at a time or as records of several:
        /// one ledger.
        #[test]
        fn any_order_and_any_repeats_give_the_same_ledger(
            (all, shuffled) in readings().prop_flat_map(|all| {
                let again = all.clone();
                (Just(all), Just(again).prop_shuffle())
            }),
            repeats in prop::collection::vec(any::<prop::sample::Index>(), 0..10),
            cut in any::<prop::sample::Index>(),
        ) {
            let straight = ledger(&all);
            let mut mixed = shuffled.clone();
            for i in &repeats {
                if !shuffled.is_empty() {
                    mixed.push(shuffled[i.index(shuffled.len())]);
                }
            }
            prop_assert_eq!(&ledger(&mixed), &straight);
            // As two records, each read twice.
            let cut = if mixed.is_empty() { 0 } else { cut.index(mixed.len()) };
            let (one, two) = (ledger(&mixed[..cut]), ledger(&mixed[cut..]));
            prop_assert_eq!(&merged(&[&two, &one, &two, &one]), &straight);
        }

        /// Each dollar once: the ledger's amount since any time is what the readings say each
        /// counter rose by, worked out from the readings themselves.
        #[test]
        fn the_amount_since_a_time_is_what_each_counter_rose_by(
            all in readings(), from in Q - 5..Q + 405,
        ) {
            let want: u64 = (0..4).map(|c| rose(&all, c, from)).sum();
            prop_assert_eq!(ledger(&all).since(at(from)), want);
            // Any time inside the quarter hour is that quarter hour.
            prop_assert_eq!(ledger(&all).since(at(from) + 899), want);
        }

        /// Sessions as they go: each start of each conversation is a counter that begins where
        /// Claude Code put it (zero, the cost it had, an older one, a fork's source's) and only
        /// grows. Whatever order the readings come in, and with repeats, the total is the sum
        /// of what each start added: a restored cost is never counted again.
        #[test]
        fn a_restart_a_resume_and_a_fork_count_only_what_they_add(
            starts in prop::collection::vec(
                (0u64..9_000_000, prop::collection::vec(0u64..3_000_000, 1..6)),
                1..8,
            ),
            swaps in prop::collection::vec(any::<prop::sample::Index>(), 0..60),
        ) {
            let mut seen: Vec<(String, i64, u64)> = Vec::new();
            let mut added = 0u64;
            for (n, (begins, steps)) in starts.iter().enumerate() {
                let counter = key(&format!("41-1796139600-{n}"), "conversation");
                let mut cost = *begins;
                // The status line's run at the start, before any response.
                seen.push((counter.clone(), at(Q) + i64::try_from(n).unwrap(), cost));
                for (i, step) in steps.iter().enumerate() {
                    cost += step;
                    added += step;
                    seen.push((counter.clone(), at(Q + 1 + i64::try_from(i).unwrap()), cost));
                }
            }
            // Every third reading given again, and the lot shuffled.
            let mut mixed = seen.clone();
            mixed.extend(seen.iter().step_by(3).cloned());
            let len = mixed.len();
            for (i, swap) in swaps.iter().enumerate() {
                mixed.swap(i % len, swap.index(len));
            }
            let mut all = Ledger::default();
            for (counter, when, cost) in &mixed {
                all.note(counter, *when, *cost);
            }
            prop_assert_eq!(all.since(at(Q)), added);
            prop_assert_eq!(all.since(0), added);
        }

        /// A month's end splits and never loses: what the readings before it said was spent
        /// since an earlier time, and what's spent since it, add up to all that's spent since
        /// the earlier time, the readings coming in any order.
        #[test]
        fn a_boundary_splits_the_amount_and_loses_none(
            (all, shuffled) in growing().prop_flat_map(|all| {
                let again = all.clone();
                (Just(all), Just(again).prop_shuffle())
            }),
            early in Q - 5..Q + 405, more in 0i64..200,
        ) {
            let late = early + more;
            let old: Vec<Seen> = shuffled.iter().filter(|r| r.1 < late).copied().collect();
            let whole = ledger(&all).since(at(early));
            let (then, since) = (ledger(&old).since(at(early)), ledger(&shuffled).since(at(late)));
            prop_assert_eq!(then + since, whole);
            // A later start never counts more.
            prop_assert!(ledger(&shuffled).since(at(late)) <= whole);
        }

        /// Pruning changes no amount since a time inside what's kept, twice is once at the
        /// later time, and what's left is bounded: a counter holds one mark older than the
        /// horizon at most, and a counter with none newer is gone.
        #[test]
        fn pruning_keeps_every_amount_a_period_can_ask_for(
            a in readings(), b in readings(),
            // A horizon among the readings, where pruning has marks to drop and to keep.
            horizon in Q - 50..Q + 450, ahead in 0i64..500, later in 0i64..500,
        ) {
            let now = horizon + KEEP;
            let whole = merged(&[&ledger(&a), &ledger(&b)]);
            // From the horizon itself, from any time after it, and from now.
            for from in [horizon, horizon + ahead, now] {
                prop_assert_eq!(pruned(&whole, now).since(at(from)), whole.since(at(from)));
            }
            prop_assert_eq!(pruned(&pruned(&whole, now), now + later), pruned(&whole, now + later));
            prop_assert_eq!(pruned(&pruned(&whole, now + later), now), pruned(&whole, now + later));
            for counter in pruned(&whole, now).0.values() {
                prop_assert!(counter.marks.range(..now - KEEP).count() <= 1);
                prop_assert!(*counter.marks.keys().next_back().unwrap() >= now - KEEP);
            }
        }

        /// A record is its session's counters whole, as far as they'd got when it was written,
        /// and pruned as of then. The TUI holds older copies of it, pruned at other times, and
        /// the saved ledger's. Merged with the record as it is now, in any order, they add
        /// nothing and take nothing away: the ledger is the record.
        #[test]
        fn older_and_pruned_copies_of_a_record_change_nothing(
            all in growing(),
            copies in prop::collection::vec((Q - 5..Q + 405, Q - 50..Q + 450), 0..5),
            first in any::<bool>(),
        ) {
            let whole = ledger(&all);
            // Each copy: the readings up to a time, pruned with a horizon somewhere among them.
            let copies: Vec<Ledger> = copies
                .iter()
                .map(|(upto, horizon)| {
                    let had: Vec<Seen> = all.iter().filter(|r| r.1 <= *upto).copied().collect();
                    pruned(&ledger(&had), horizon + KEEP)
                })
                .collect();
            let mut parts: Vec<&Ledger> = copies.iter().collect();
            parts.insert(if first { 0 } else { parts.len() }, &whole);
            prop_assert_eq!(merged(&parts), whole);
        }

        /// A correction by hand: the amount is what the user said, plus what's spent since,
        /// whatever order the later readings come in.
        #[test]
        fn a_correction_counts_on_from_what_the_user_set(
            before in readings(),
            (after, shuffled) in readings().prop_flat_map(|all| {
                let again = all.clone();
                (Just(all), Just(again).prop_shuffle())
            }),
            said in 0u64..900_000_000,
        ) {
            let period = Period { start: at(Q - 10), end: at(Q + 5000), date: 20261201 };
            let mut total = Total::default();
            total.fold(&ledger(&before));
            let counted = total.spent(&period);
            total.correct(&period, said);
            prop_assert_eq!(total.spent(&period), said);
            let mut other = Total { correction: total.correction, ..Total::default() };
            other.fold(&ledger(&before));
            total.fold(&ledger(&after));
            other.fold(&ledger(&shuffled));
            let all: Vec<Seen> = before.iter().chain(&after).copied().collect();
            let now = ledger(&all).since(period.start);
            // A late reading dated before the period can lower what's counted in it.
            let want = i128::from(said) + i128::from(now) - i128::from(counted);
            prop_assert_eq!(i128::from(total.spent(&period)), want.max(0));
            prop_assert_eq!(other.spent(&period), total.spent(&period));
            // It's of its period only: the next one starts from what's counted.
            let next = Period { start: at(Q + 5000), end: at(Q + 9000), date: 20270101 };
            prop_assert_eq!(total.spent(&next), 0);
            // Taken back, the ledger's own count shows.
            prop_assert!(total.uncorrect() && !total.uncorrect());
            prop_assert_eq!(total.spent(&period), now);
        }

        /// A record's text and the saved ledger's are others' to write: any bytes give a ledger
        /// or none, never a failure, and what's read is written back as read.
        #[test]
        fn any_text_reads_as_a_ledger_or_as_none(
            text in prop_oneof![
                any::<String>(),
                r#"\{"counters":\{("[0-9a-f]{16}":\{"base":-?[0-9]{1,20},"marks":\[(\[-?[0-9]{1,12},-?[0-9]{1,20}\],?){0,4}\]\},?){0,3}\}\}"#,
                r#"\{"format":[0-9],"counters":[\[\]{}"a-z0-9:,]{0,30},"correction":\{"period":[0-9]{1,12},"by":-?[0-9]{1,20}\}\}"#,
            ],
        ) {
            if let Some(read) = parse_record(&text) {
                let again = parse_record(&json!({ "counters": read.json() }).to_string());
                prop_assert_eq!(again, Some(read.clone()));
                let _ = read.since(0);
                for counter in read.0.values() {
                    prop_assert!(counter.base <= MOST);
                    let amounts = |cost: &u64| counter.base <= *cost && *cost <= MOST;
                    prop_assert!(counter.marks.values().all(amounts));
                }
            }
            if let Ok(total) = Total::parse(&text) {
                let again = Total::parse(&total.text()).unwrap();
                prop_assert_eq!((again.ledger, again.correction), (total.ledger, total.correction));
            }
            let _ = reading(&text);
        }

        /// Whatever a status line's input holds for the cost, it's an amount or nothing.
        #[test]
        fn a_cost_is_an_amount_or_nothing(cost in any::<f64>(), id in ".{0,300}") {
            let input = json!({ "session_id": id, "cost": { "total_cost_usd": cost } }).to_string();
            if let Some((session, micros)) = reading(&input) {
                prop_assert!(micros <= MOST && !session.is_empty() && session.len() <= 256);
                prop_assert!(cost >= -0.0000005 && cost.is_finite());
            }
        }

        /// What the user types is dollars and cents exactly, or nothing.
        #[test]
        fn dollars_read_back_as_typed(
            whole in 0u64..2_000_000_000, cents in 0u64..100, text in ".{0,12}",
        ) {
            let typed = format!("{whole}.{cents:02}");
            let want = Some(whole * 1_000_000 + cents * 10_000).filter(|m| *m <= MOST);
            prop_assert_eq!(dollars(&typed), want);
            prop_assert_eq!(dollars(&format!(" ${typed} ")), want);
            if let Some(m) = want {
                prop_assert_eq!(in_dollars(m), typed);
            }
            if let Some(m) = dollars(&text) {
                prop_assert!(m <= MOST && m % 10_000 == 0);
            }
        }

        /// A period holds its day, starts on the reset day or the month's last, and the next
        /// starts where it ends.
        #[test]
        fn a_period_is_a_month_from_the_reset_day(
            year in 1999i32..2101, month in 1u32..=12, date in 1u32..=31, day in 1u32..=31,
        ) {
            let today = (year, month, date.min(days_in(year, month)));
            let (from, to) = span(today, day);
            prop_assert!(from <= today && today < to);
            for edge in [from, to] {
                prop_assert_eq!(edge.2, day.min(days_in(edge.0, edge.1)));
            }
            // A month apart.
            let months = |d: Date| d.0 * 12 + i32::try_from(d.1).unwrap();
            prop_assert_eq!(months(to) - months(from), 1);
            // The day the next one starts is in the next one, which starts on it.
            prop_assert_eq!(span(to, day).0, to);
            // The day before this one started was in the one before, which ended here.
            let eve = if from.2 > 1 {
                (from.0, from.1, from.2 - 1)
            } else if from.1 > 1 {
                (from.0, from.1 - 1, days_in(from.0, from.1 - 1))
            } else {
                (from.0 - 1, 12, 31)
            };
            prop_assert_eq!(span(eve, day).1, from);
        }
    }

    #[test]
    fn a_counter_counts_from_where_it_started() {
        // As Claude Code 2.1.333 gave them (measured 1 December 2026), in millionths.
        let fresh = key("41-1796139600-1", "895c354a");
        let mut all = Ledger::default();
        // A fresh start: zero before the first response, then two responses and a compaction.
        for (q, cost) in [(Q, 0), (Q, 5_801), (Q, 9_975)] {
            all.note(&fresh, at(q), cost);
        }
        assert_eq!(all.since(0), 9_975);
        // Resumed after a clean exit: the cost it had, which isn't spent again.
        let resumed = key("41-1796139600-2", "895c354a");
        all.note(&resumed, at(Q + 1), 9_975);
        assert_eq!(all.since(0), 9_975);
        all.note(&resumed, at(Q + 1), 15_839);
        assert_eq!(all.since(0), 15_839);
        // Killed, and resumed at the cost of its last clean exit: an older one. What it spends
        // from there is new.
        let killed = key("41-1796139600-3", "895c354a");
        all.note(&killed, at(Q + 2), 9_975);
        all.note(&killed, at(Q + 2), 12_000);
        assert_eq!(all.since(0), 15_839 + 2_025);
        // A fork starts at its source's cost under its own id; resumed after a kill before it
        // ever ended cleanly, at zero.
        let fork = key("41-1796139600-4", "b5c24a03");
        all.note(&fork, at(Q + 3), 5_092);
        all.note(&fork, at(Q + 3), 10_822);
        let again = key("41-1796139600-5", "b5c24a03");
        all.note(&again, at(Q + 4), 0);
        all.note(&again, at(Q + 4), 700);
        assert_eq!(all.since(0), 15_839 + 2_025 + 5_730 + 700);
        // `/clear` in the same start: a new conversation id, from zero.
        let cleared = key("41-1796139600-5", "0f0f0f0f");
        all.note(&cleared, at(Q + 5), 0);
        all.note(&cleared, at(Q + 5), 6_000);
        assert_eq!(all.since(0), 15_839 + 2_025 + 5_730 + 700 + 6_000);
    }

    #[test]
    fn a_months_end_puts_each_reading_in_its_month() {
        let (one, two) = (name(1), name(2));
        let mut all = Ledger::default();
        // A session that ran across the month's end, at quarter hour Q + 100.
        all.note(&one, at(Q + 90), 0);
        all.note(&one, at(Q + 99), 40_000_000);
        all.note(&one, at(Q + 100), 41_000_000);
        all.note(&one, at(Q + 130), 55_000_000);
        // One that started after it.
        all.note(&two, at(Q + 120), 0);
        all.note(&two, at(Q + 121), 7_000_000);
        assert_eq!(all.since(at(Q + 100)), 15_000_000 + 7_000_000);
        assert_eq!(all.since(at(Q)), 55_000_000 + 7_000_000);
        // A reading dated in the last quarter hour before it arrives late: still last month's.
        all.note(&one, at(Q + 99) + 800, 40_500_000);
        assert_eq!(all.since(at(Q + 100)), 14_500_000 + 7_000_000);
    }

    #[test]
    fn pruning_keeps_what_a_counter_had_reached_by_the_horizon() {
        let mut all = ledger(&[
            (1, Q, 0),
            (1, Q + 5, 2_000_000),
            (1, Q + 10, 5_000_000),
            (1, Q + 20, 9_000_000),
            (1, Q + KEEP + 5, 12_000_000),
            (2, Q, 0),
            (2, Q + 3, 4_000_000),
        ]);
        let (before, horizon) = (all.clone(), Q + 15);
        all.prune(at(horizon + KEEP));
        // Of the first counter's three marks before the horizon, the last stays: 5 dollars by
        // then, so 7 since. The second has none after it, and goes: it rose by nothing since.
        let marks = |l: &Ledger| l.0.values().map(|c| c.marks.len()).collect::<Vec<_>>();
        assert_eq!((marks(&before), marks(&all)), (vec![5, 2], vec![3]));
        for from in [horizon, Q + 20, Q + 21, Q + KEEP + 5, Q + KEEP + 6] {
            assert_eq!(all.since(at(from)), before.since(at(from)), "{from}");
        }
        assert_eq!(all.since(at(horizon)), 7_000_000);
        // Before the horizon the pruned ledger no longer knows: nothing asks that far back.
        assert_eq!((before.since(at(Q + 7)), all.since(at(Q + 7))), (10_000_000, 12_000_000));
    }

    #[test]
    fn a_reading_that_cannot_be_one_is_passed_over() {
        let mut all = Ledger::default();
        all.note(&name(1), -1, 5);
        all.note(&name(1), LATEST + 1, 5);
        all.note(&name(1), at(Q), MOST + 1);
        all.note("not a key", at(Q), 5);
        assert_eq!(all, Ledger::default());
        // The key is a hash of both ids, and neither's text.
        assert!(is_key(&key("41-1796139600-1", "895c354a-6e40")));
        assert_ne!(key("ab", "c"), key("a", "bc"));
    }

    #[test]
    fn reads_the_cost_of_a_status_line_with_or_without_limits() {
        let fixture =
            |name: &str| std::fs::read_to_string(format!("tests/fixtures/limits/{name}")).unwrap();
        // A login that reports no limits: its input has the cost and no `rate_limits`.
        let (session, cost) = reading(&fixture("claude-cost.json")).unwrap();
        assert_eq!((session.as_str(), cost), ("5f0c1d2e-0000-4000-8000-000000000055", 6_347));
        assert_eq!(crate::limits::parse_claude(&fixture("claude-cost.json"), 1), None);
        // And one that does.
        assert_eq!(reading(&fixture("claude-week.json")).map(|r| r.1), Some(10_941));
        for odd in [
            "",
            "[]",
            r#"{"cost":{"total_cost_usd":1}}"#,
            r#"{"session_id":"","cost":{"total_cost_usd":1}}"#,
            r#"{"session_id":"a","cost":{"total_cost_usd":-1}}"#,
            r#"{"session_id":"a","cost":{"total_cost_usd":"1"}}"#,
            r#"{"session_id":"a","cost":{"total_cost_usd":1e30}}"#,
            r#"{"session_id":7,"cost":{"total_cost_usd":1}}"#,
        ] {
            assert_eq!(reading(odd), None, "{odd}");
        }
    }

    #[test]
    fn a_record_is_written_only_when_a_reading_says_something_new() {
        let dir = store::state_dir().join("spend-record");
        let status = dir.join("ENG-52.json");
        let now = at(Q);
        save(&status, "41-7", "sid", 0, now).unwrap();
        save(&status, "41-7", "sid", 6_347, now + 5).unwrap();
        let text = std::fs::read_to_string(file(&status)).unwrap();
        let counter = key("41-7", "sid");
        assert_eq!(
            text,
            format!(r#"{{"counters":{{"{counter}":{{"base":0,"marks":[[{Q},6347]]}}}}}}"#)
        );
        // The same cost again, as an idle session's timer gives it: the file is left alone.
        std::fs::write(file(&status), format!("{text} ")).unwrap();
        save(&status, "41-7", "sid", 6_347, now + QUARTER * 3).unwrap();
        assert_eq!(std::fs::read_to_string(file(&status)).unwrap(), format!("{text} "));
        // Another start of the session is another counter, in the same record.
        save(&status, "41-8", "sid", 6_347, now + QUARTER * 4).unwrap();
        save(&status, "41-8", "sid", 8_000, now + QUARTER * 4).unwrap();
        let record = read(&file(&status)).unwrap();
        assert_eq!((record.0.len(), record.since(0)), (2, 6_347 + 1_653));
        // Two months on, the old counters are gone from it and the new one is there.
        let later = now + (KEEP + 10) * QUARTER;
        save(&status, "41-9", "sid", 100, later).unwrap();
        assert_eq!(read(&file(&status)).unwrap(), {
            let mut only = Ledger::default();
            only.note(&key("41-9", "sid"), later, 100);
            only
        });
        // A record that isn't one is started again.
        std::fs::write(file(&status), "{").unwrap();
        assert_eq!(read(&file(&status)), None);
        save(&status, "41-9", "sid", 100, later).unwrap();
        assert_eq!(read(&file(&status)).unwrap().0.len(), 1);
    }

    #[test]
    fn the_saved_ledger_comes_back_and_a_file_it_cannot_read_is_left_alone() {
        let path = Total::path();
        let _ = std::fs::remove_file(&path);
        let fresh = Total::load();
        assert!(fresh.ledger == Ledger::default() && fresh.unreadable().is_none());
        let period = Period { start: at(Q), end: at(Q + 3000), date: 20261201 };
        let mut total = Total::default();
        total.fold(&ledger(&[(1, Q, 0), (1, Q + 1, 30_000_000)]));
        total.correct(&period, 45_000_000);
        total.save(at(Q + 2)).unwrap();
        let back = Total::load();
        assert_eq!((back.spent(&period), back.corrected(&period)), (45_000_000, true));
        assert_eq!(back.ledger, total.ledger);
        // A key a newer taskman added is kept through a save.
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["format"], 1);
        v["budget"] = json!({ "stop_at": 90 });
        std::fs::write(&path, v.to_string()).unwrap();
        let mut newer = Total::load();
        newer.save(at(Q + 2)).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["budget"], json!({ "stop_at": 90 }));
        // A newer format, and a file that isn't JSON: left as they are, and said.
        for text in [r#"{"format":2,"counters":{}}"#, "not json", "[]"] {
            std::fs::write(&path, text).unwrap();
            let mut total = Total::load();
            assert!(total.unreadable().unwrap().contains("spend.json"), "{text}");
            assert_eq!(total.ledger, Ledger::default());
            assert!(total.save(at(Q)).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn records_no_ticket_owns_are_found() {
        let dir = store::state_dir().join("spend-strays");
        let _ = std::fs::remove_dir_all(&dir);
        let project = dir.join("acme-1f");
        std::fs::create_dir_all(project.join("deeper")).unwrap();
        for file in ["ENG-52.spend", "ENG-53.spend", "ENG-53.json", "ENG-53.limits"] {
            std::fs::write(project.join(file), "{}").unwrap();
        }
        std::fs::write(project.join("deeper/ENG-54.spend"), "{}").unwrap();
        std::fs::write(dir.join("loose.spend"), "{}").unwrap();
        let owned = BTreeSet::from([project.join("ENG-52.spend")]);
        assert_eq!(strays(&dir, &owned), [project.join("ENG-53.spend")]);
        assert_eq!(strays(&dir.join("missing"), &owned), Vec::<PathBuf>::new());
    }

    #[test]
    fn the_reset_day_is_the_months_last_where_the_month_is_short() {
        // The first: the calendar month.
        assert_eq!(span((2026, 12, 1), 1), ((2026, 12, 1), (2027, 1, 1)));
        assert_eq!(span((2026, 12, 31), 1), ((2026, 12, 1), (2027, 1, 1)));
        // The 15th, before and from it.
        assert_eq!(span((2026, 12, 14), 15), ((2026, 11, 15), (2026, 12, 15)));
        assert_eq!(span((2026, 12, 15), 15), ((2026, 12, 15), (2027, 1, 15)));
        // The 31st: February's last day, in a leap year and not; then the 31st again.
        assert_eq!(span((2027, 2, 10), 31), ((2027, 1, 31), (2027, 2, 28)));
        assert_eq!(span((2027, 2, 28), 31), ((2027, 2, 28), (2027, 3, 31)));
        assert_eq!(span((2028, 2, 28), 31), ((2028, 1, 31), (2028, 2, 29)));
        assert_eq!(span((2027, 4, 30), 31), ((2027, 4, 30), (2027, 5, 31)));
        assert_eq!(span((2027, 1, 5), 31), ((2026, 12, 31), (2027, 1, 31)));
    }

    #[test]
    fn the_period_now_is_in_starts_at_a_local_midnight() {
        let now = crate::util::now();
        for day in [1, 15, 28, 31] {
            let p = Period::at(now, day).unwrap();
            assert!(p.start <= now && now < p.end, "{day}: {p:?}");
            // 28 to 31 days, give or take the hour the clocks change by.
            assert!((27 * 86_400..=32 * 86_400).contains(&(p.end - p.start)), "{day}: {p:?}");
            let from = local_date(p.start).unwrap();
            assert_eq!(local_midnight(from), Some(p.start));
            assert_eq!(p.date, u32::try_from(from.0).unwrap() * 10_000 + from.1 * 100 + from.2);
            assert_eq!(from.2, u32::from(day).min(days_in(from.0, from.1)));
            // Its last second is still in it, and its end is the next one's start.
            assert_eq!(Period::at(p.end - 1, day), Some(p));
            assert_eq!(Period::at(p.end, day).unwrap().start, p.end);
        }
        // A day that isn't one is read as the nearest.
        assert_eq!(Period::at(now, 0), Period::at(now, 1));
        assert_eq!(Period::at(now, 200), Period::at(now, 31));
    }

    #[test]
    fn the_estimate_is_the_share_of_the_cap() {
        let period = Period { start: at(Q), end: at(Q + 3000), date: 20261201 };
        let mut total = Total::default();
        assert_eq!(total.estimate(Cli::Claude, 500_000_000, &period).used, 0.0);
        total.fold(&ledger(&[(1, Q, 0), (1, Q + 1, 215_000_000)]));
        let e = total.estimate(Cli::Claude, 500_000_000, &period);
        assert_eq!((e.cli, e.used, e.resets_at), (Cli::Claude, 43.0, at(Q + 3000)));
        // Over the cap it goes past 100.
        assert_eq!(total.estimate(Cli::Claude, 100_000_000, &period).used, 215.0);
        // A correction below what's counted can't take it under nothing.
        total.correct(&period, 0);
        total.ledger = Ledger::default();
        assert_eq!(total.spent(&period), 0);
    }

    #[test]
    fn amounts_are_typed_as_dollars_and_cents() {
        assert_eq!(dollars("500"), Some(500_000_000));
        assert_eq!(dollars("$499.50"), Some(499_500_000));
        assert_eq!(dollars(" $ 0.5 "), Some(500_000));
        assert_eq!(dollars("0"), Some(0));
        for odd in
            ["", "$", "1,200", "1.200,50", "12.345", "5.", ".5", "-5", "1e3", "five", "99999999999"]
        {
            assert_eq!(dollars(odd), None, "{odd}");
        }
        assert_eq!(in_dollars(431_204_999), "431.20");
        assert_eq!(in_dollars(431_205_000), "431.21");
        assert_eq!(in_dollars(0), "0.00");
        assert_eq!(micros(0.006347210000000001), Some(6_347));
        assert_eq!(micros(f64::NAN), None);
        assert_eq!(micros(-0.1), None);
        assert_eq!(usd(499_500_000), 499.5);
    }
}
