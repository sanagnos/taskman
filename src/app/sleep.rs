//! Sleeping sessions: a session nobody has looked at for a while is stopped to free the memory of
//! its CLI and its MCP servers, and starts again, on the same conversation, when it's selected.
//! A third reason beside the time and the cap: at the usage limit the user set for its CLI, every
//! session of it the user hasn't asked for stops once its turn has ended (`Facts::held`), agents
//! and the selected one too. The decisions are pure functions (`due`, `Facts`) so they're tested
//! without a session; the rest looks at a session's process tree off the UI thread, since its
//! hooks report only the background work its CLI lists as a turn ends (`Watch::background`), and
//! stops it through `TicketView::sleep`. See "Sleeping sessions" in docs/design.md.

use super::sync::Msg;
use super::{AgentState, App, Id};
use crate::proctree;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// How long after it starts a session's process tree is taken as its own (the CLI's MCP servers
/// and helpers), unless the setting is shorter than four times this (`settle`).
const SETTLE: Duration = Duration::from_secs(30);

/// How long before looking again at a session that had work running, unless the setting is shorter
/// than twice this (`recheck`).
const RECHECK: Duration = Duration::from_secs(60);

/// How long after it starts or was last selected the cap leaves alone a session that hasn't had a
/// turn since (`Watch::fresh`) and is waiting for an agent: one that started a new conversation, a
/// start `taskman wake` asked for, or a running session a wake answered for (`app::wake`). A ticket
/// an agent just added or woke waits for the agent's message, and without this it would be the
/// first to go whenever the rest are working or agents, 30 s after it started (`SETTLE`). Bounded,
/// not until its first turn: a session nobody ever writes to would otherwise hold its memory for
/// good, which is what the cap is for. A session that resumes its conversation otherwise (taskman
/// starting again, a sleeping ticket selected) gets none, or every start would keep all of a
/// project's tickets up for this long.
const FRESH: Duration = Duration::from_secs(10 * 60);

/// How long a session is left awake for the tasks its CLI said were still running in the
/// background as its turn ended (`Watch::background`): subagents and the like, which run inside
/// the CLI, so the process tree can't show when they end. Each one's end starts a turn, whose own
/// end says what still runs, so the time only counts when no hook comes: a task that hangs, a
/// turn the user interrupted (which fires no hook), a CLI that stopped saying. Then the session
/// is judged as before, by its state and what runs under it, rather than kept up for good.
const BACKGROUND: Duration = Duration::from_secs(3600);

/// What the Settings presets for sleeping offer, in seconds; None never.
const AFTER: [Option<u64>; 6] = [Some(900), Some(1800), Some(3600), Some(7200), Some(14_400), None];

/// What the presets for the cap offer; None for no limit.
const CAP: [Option<usize>; 10] =
    [None, Some(2), Some(3), Some(4), Some(5), Some(6), Some(8), Some(10), Some(15), Some(20)];

/// What taskman keeps about a running session to tell whether it can sleep.
pub(super) struct Watch {
    /// When the session started, or the user last had it selected: sleeping is counted from the
    /// later.
    pub(super) selected: Instant,
    pub(super) started: Instant,
    /// The CLI's descendants once it had settled: its own servers, not work in progress.
    pub(super) baseline: Option<HashSet<u32>>,
    /// A look at the process tree is running.
    pub(super) scanning: bool,
    /// When the process tree last showed work running.
    pub(super) busy: Option<Instant>,
    /// It started a new conversation, or `taskman wake` asked for its start or answered for it
    /// running, and its hooks haven't reported a turn (working or needs you) since: the cap leaves
    /// it for `FRESH`.
    pub(super) fresh: bool,
    /// Since when its CLI has had tasks of its own running in the background with its turn
    /// ended (`Record::background`), as its hooks last said: it's left awake for them, for
    /// `BACKGROUND` at most.
    pub(super) background: Option<Instant>,
    /// The user typed into it and has neither sent that nor cleared it since
    /// (`TicketView::typed`): a draft in its prompt, which the usage limit doesn't stop it over.
    pub(super) draft: bool,
}

impl Watch {
    /// A session started at `now`; `fresh` if it starts a new conversation.
    pub(super) fn new(now: Instant, fresh: bool) -> Self {
        Self {
            selected: now,
            started: now,
            baseline: None,
            scanning: false,
            busy: None,
            fresh,
            background: None,
            draft: false,
        }
    }
}

/// Why a process tree is looked at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Scan {
    /// The session has settled: what runs under it now is its own.
    Baseline,
    /// The session is due to sleep: anything else under it is work in progress.
    Check,
}

/// What decides whether one session may sleep, apart from the process tree.
#[derive(Clone, Copy, Debug)]
pub(super) struct Facts {
    pub state: AgentState,
    /// It has a CLI that hasn't ended.
    pub running: bool,
    /// Agents stay awake, but at their CLI's usage limit (`held`): see "Sleeping sessions" in
    /// docs/design.md.
    pub agent: bool,
    pub selected: bool,
    /// In another terminal, or being handed there.
    pub away: bool,
    /// Its last CLI is still being reaped.
    pub reaping: bool,
    /// Its process tree has a baseline, so what's new under it can be told.
    pub settled: bool,
    /// Its CLI ended, and the session is still held with all its history.
    pub ended: bool,
    /// Its state was seen since it changed.
    pub seen: bool,
    /// Since it started or was last selected.
    pub idle: Duration,
    /// It waits for an agent's first message, with no turn since (`Watch::fresh`).
    pub fresh: bool,
    /// Its CLI's usage is at the limit the user set, and the user hasn't asked for this session
    /// since (`App::held`): it stops once its turn has ended, whatever else it is.
    pub held: bool,
    /// Its CLI still runs tasks in the background, as its last turn's end said, no longer ago
    /// than `BACKGROUND` (`Watch::background`).
    pub background: bool,
    /// Text the user typed into it waits unsent (`Watch::draft`).
    pub draft: bool,
    /// Its process tree showed work under it when last looked at, no longer ago than `recheck`.
    pub busy: bool,
}

impl Facts {
    /// Whether the session's turn is over, and with it the work it started: it waits on you or
    /// on nothing. Never one that's working, needs you, is handed off or still being reaped; nor
    /// one whose CLI still runs tasks in the background, which is work under way as a turn is.
    fn over(&self) -> bool {
        self.running
            && !self.away
            && !self.reaping
            && !self.background
            && matches!(self.state, AgentState::Idle | AgentState::Done)
    }

    /// Whether the session's turn is over (`over`) with nothing of its own in the way of
    /// stopping it: never one too new for its process tree to be told from work under it.
    fn quiet(&self) -> bool {
        self.over() && self.settled
    }

    /// Whether the session may sleep as far as it itself goes, however long it's been idle: its
    /// turn has ended (`quiet`), and nothing else depends on it, as it does on an agent or the
    /// one in front of you.
    fn restful(&self) -> bool {
        self.quiet() && !self.agent && !self.selected
    }

    /// Whether the session is on its way to being stopped for its CLI's usage limit: held, its
    /// turn over. An agent and the selected one too, at once and whatever the grace: the limit
    /// is for a machine left to itself, with any session selected, and what's spared is only
    /// what the user asked for, a draft they left in it included: stopping it would lose that.
    fn going(&self) -> bool {
        self.held && !self.draft && self.over()
    }

    /// Whether the session stops for its CLI's usage limit now (`going`): once it has settled,
    /// so that work under it can be told.
    fn stopped(&self) -> bool {
        self.going() && self.settled
    }

    /// Whether the session will still be running after this look: not one the usage limit
    /// stops, unless work under it keeps it up meanwhile.
    fn stays(&self) -> bool {
        self.running && (!self.stopped() || self.busy)
    }

    /// Whether an ended session may be let go but for its last screen: its ending was seen, and
    /// it isn't in front of you. It isn't put to sleep: it stays ended.
    fn spent(&self) -> bool {
        self.ended && self.seen && !self.selected && !self.away && !self.reaping
    }
}

/// What `due` found, by place in its `facts`.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Due {
    /// To put to sleep.
    pub sleep: Vec<usize>,
    /// Ended, to let go of all but their last screen (`TicketView::release_ended`).
    pub release: Vec<usize>,
}

/// The sessions to put to sleep: the restful ones unselected for `after`; past `cap` sessions
/// running, the longest-unselected restful ones until it's met, leaving out a fresh one for
/// `FRESH` after it started or was last selected; and those stopped for their CLI's usage limit
/// (`Facts::stopped`). And the ended ones to let go of, once seen and then unselected for
/// `after`.
pub(super) fn due(facts: &[Facts], after: Option<Duration>, cap: Option<usize>) -> Due {
    let long = |f: &Facts| after.is_some_and(|a| f.idle >= a);
    let release = (0..facts.len()).filter(|&i| facts[i].spent() && long(&facts[i])).collect();
    let mut out: Vec<usize> = (0..facts.len())
        .filter(|&i| facts[i].stopped() || (facts[i].restful() && long(&facts[i])))
        .collect();
    if let Some(cap) = cap {
        // Those the usage limit stops are going anyway: the cap is met from the rest, and from
        // one of them that work under it keeps up, which may be for hours.
        let staying = facts.iter().filter(|f| f.stays()).count();
        let excess = staying.saturating_sub(cap);
        let waiting = |f: &Facts| f.fresh && f.idle < FRESH;
        let mut oldest: Vec<usize> = (0..facts.len())
            .filter(|&i| facts[i].restful() && !facts[i].stopped() && !waiting(&facts[i]))
            .collect();
        // Longest idle first; the earlier in the list among equals, so the order is stable.
        oldest.sort_by_key(|&i| (std::cmp::Reverse(facts[i].idle), i));
        out.extend(oldest.into_iter().take(excess));
    }
    out.sort_unstable();
    out.dedup();
    Due { sleep: out, release }
}

/// How long after it starts a session's process tree is taken as its own.
fn settle(after: Option<Duration>) -> Duration {
    after.map_or(SETTLE, |a| SETTLE.min(a / 4))
}

/// How long before a session that had work running is looked at again.
fn recheck(after: Option<Duration>) -> Duration {
    after.map_or(RECHECK, |a| RECHECK.min(a / 2))
}

/// Whether anything runs under a session that didn't when it settled: its descendants now, minus
/// its baseline. A session without a baseline is not known to be free of work.
fn working(baseline: Option<&HashSet<u32>>, now: &HashSet<u32>) -> bool {
    baseline.is_none_or(|b| !now.is_subset(b))
}

/// A time setting's words: "30 min", "2 hours", "never".
pub(super) fn after_label(secs: Option<u64>) -> String {
    match secs {
        None => "never".into(),
        Some(s) if s % 3600 == 0 => match s / 3600 {
            1 => "1 hour".into(),
            h => format!("{h} hours"),
        },
        Some(s) if s % 60 == 0 => format!("{} min", s / 60),
        Some(s) => format!("{s} s"),
    }
}

/// The values the sleep setting's field cycles through: the presets, and `current` when it's none
/// of them (set by hand in the config file).
pub(super) fn after_choices(current: Option<u64>) -> Vec<Option<u64>> {
    let mut v = AFTER.to_vec();
    if !v.contains(&current) {
        v.push(current);
    }
    v
}

pub(super) fn cap_label(cap: Option<usize>) -> String {
    cap.map_or_else(|| "no limit".into(), |n| format!("{n} sessions"))
}

pub(super) fn cap_choices(current: Option<usize>) -> Vec<Option<usize>> {
    let mut v = CAP.to_vec();
    if !v.contains(&current) {
        v.push(current);
    }
    v
}

impl App {
    /// Called each tick: looks at which sessions have settled and which are due to sleep, and has
    /// their process trees looked at (`scan`). `now` is when the tick is.
    pub(super) fn sleep_tick(&mut self, now: Instant) {
        if let Some(tv) = self.tickets.get_mut(self.sel) {
            tv.watch.selected = now;
        }
        let after = self.config.sleep_after.map(Duration::from_secs);
        let cap = self.config.max_awake;
        let settle = settle(after);
        // Each session's own processes are noted as it settles, whatever the settings. Noted
        // only once something could sleep, a session's baseline would take in what it had
        // started by then: with sleeping set to never, a dev server running when a usage limit
        // is reached, or when a setting is turned on, would pass for the CLI's own and go down
        // with it.
        for i in 0..self.tickets.len() {
            let tv = &self.tickets[i];
            let Some(pid) = tv.session.as_ref().filter(|s| !s.exited()).map(|s| s.pid()) else {
                continue;
            };
            if tv.watch.baseline.is_none()
                && !tv.watch.scanning
                && now.saturating_duration_since(tv.watch.started) >= settle
            {
                match pid {
                    Some(pid) => self.scan(i, Scan::Baseline, pid),
                    // No process behind it (a test's fake): nothing runs under it.
                    None => self.tickets[i].watch.baseline = Some(HashSet::new()),
                }
            }
        }
        // With both settings off, only a usage limit puts a session to sleep.
        if after.is_none() && cap.is_none() && self.limited.is_empty() {
            return;
        }
        let due = due(&self.facts(now), after, cap);
        for &i in &due.release {
            self.tickets[i].release_ended();
            self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        for i in due.sleep {
            let tv = &self.tickets[i];
            let recent =
                tv.watch.busy.is_some_and(|at| now.saturating_duration_since(at) < recheck(after));
            if tv.watch.scanning || recent {
                continue;
            }
            match tv.session.as_ref().and_then(|s| s.pid()) {
                Some(pid) => self.scan(i, Scan::Check, pid),
                None => self.put_to_sleep(i),
            }
        }
    }

    fn facts(&self, now: Instant) -> Vec<Facts> {
        let within = |at: Option<Instant>, time: Duration| {
            at.is_some_and(|at| now.saturating_duration_since(at) < time)
        };
        let recheck = recheck(self.config.sleep_after.map(Duration::from_secs));
        self.tickets
            .iter()
            .enumerate()
            .map(|(i, tv)| Facts {
                state: tv.status.state,
                running: tv.session.as_ref().is_some_and(|s| !s.exited()),
                agent: tv.t.agent.is_some(),
                selected: i == self.sel,
                away: tv.away.is_some(),
                reaping: tv.reaping(),
                settled: tv.watch.baseline.is_some(),
                ended: tv.session.as_ref().is_some_and(|s| s.exited())
                    && tv.status.state == AgentState::Exited,
                seen: tv.status.seen,
                idle: now.saturating_duration_since(tv.watch.selected),
                fresh: tv.watch.fresh,
                held: self.held(tv),
                background: within(tv.watch.background, BACKGROUND),
                draft: tv.watch.draft,
                busy: within(tv.watch.busy, recheck),
            })
            .collect()
    }

    /// Whether session `i` is on its way to being stopped for its CLI's usage limit at `now`
    /// (`Facts::going`): `taskman wake` isn't told that one is awake.
    pub(super) fn stops_at_limit(&self, i: usize, now: Instant) -> bool {
        self.facts(now).get(i).is_some_and(Facts::going)
    }

    /// Looks at session `i`'s process tree on a thread, for `Msg::Scanned`.
    pub(super) fn scan(&mut self, i: usize, kind: Scan, pid: u32) {
        let tv = &mut self.tickets[i];
        let Some(launch) = tv.launch.clone() else { return };
        tv.watch.scanning = true;
        let id: Id = (tv.t.repo.clone(), tv.t.key.clone());
        let failed = (id.clone(), launch.clone());
        self.reporter().spawn(
            "looking at a session's processes".into(),
            move || Msg::Scanned(id, launch, kind, proctree::descendants(pid)),
            move |e| Msg::Scanned(failed.0, failed.1, kind, Err(e)),
        );
    }

    /// What a look at a process tree found (`scan`). A session that has started again since, or
    /// stopped, isn't the one looked at. A look that failed changes nothing: the session stays
    /// awake until the next.
    pub(super) fn scanned(
        &mut self,
        id: &Id,
        launch: &str,
        kind: Scan,
        found: Result<HashSet<u32>, String>,
    ) {
        let now = Instant::now();
        let Some(i) = self.tickets.iter().position(|tv| tv.t.is(&id.0, &id.1)) else { return };
        let tv = &mut self.tickets[i];
        if tv.launch.as_deref() != Some(launch) || tv.session.is_none() {
            return;
        }
        tv.watch.scanning = false;
        let Ok(found) = found else { return };
        match kind {
            Scan::Baseline => tv.watch.baseline = Some(found),
            Scan::Check if working(tv.watch.baseline.as_ref(), &found) => {
                tv.watch.busy = Some(now);
            }
            Scan::Check => {
                // Asked again now: it may have been selected, or started working, meanwhile.
                let after = self.config.sleep_after.map(Duration::from_secs);
                if due(&self.facts(now), after, self.config.max_awake).sleep.contains(&i) {
                    self.put_to_sleep(i);
                }
            }
        }
    }

    /// Stops session `i` the way a restart does (`TicketView::stop_session`), leaving it asleep:
    /// shown so, and started again, on the same conversation, when it's selected, or at its
    /// CLI's usage limit when the user asks (`App::held`).
    fn put_to_sleep(&mut self, i: usize) {
        self.tickets[i].sleep();
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AgentState::{Done, Exited, Idle, Needs, Working};

    const HOUR: Duration = Duration::from_secs(3600);

    /// The sessions `due` puts to sleep.
    fn sleeps(facts: &[Facts], after: Option<Duration>, cap: Option<usize>) -> Vec<usize> {
        let due = due(facts, after, cap);
        assert!(due.release.is_empty(), "{due:?}");
        due.sleep
    }

    fn idle_for(mins: u64) -> Facts {
        Facts {
            state: Idle,
            running: true,
            agent: false,
            selected: false,
            away: false,
            reaping: false,
            settled: true,
            ended: false,
            seen: false,
            idle: Duration::from_secs(mins * 60),
            fresh: false,
            held: false,
            background: false,
            draft: false,
            busy: false,
        }
    }

    /// A session whose CLI ended, unselected for `mins`.
    fn ended_for(mins: u64) -> Facts {
        Facts { state: Exited, running: false, ended: true, seen: true, ..idle_for(mins) }
    }

    /// An ended session is let go but for its last screen, never put to sleep: once its ending
    /// was seen, after the time, and not while it's in front of you.
    #[test]
    fn an_ended_session_is_released_once_seen_and_unselected_for_the_time() {
        let s = [ended_for(59), ended_for(60), idle_for(90), ended_for(300)];
        assert_eq!(due(&s, Some(HOUR), None), Due { sleep: vec![2], release: vec![1, 3] });
        assert_eq!(due(&s, None, Some(1)), Due::default(), "never, whatever the cap");
        let not = [
            Facts { seen: false, ..ended_for(600) },
            Facts { selected: true, ..ended_for(600) },
            Facts { away: true, ..ended_for(600) },
            Facts { reaping: true, ..ended_for(600) },
        ];
        for f in not {
            assert_eq!(due(&[f], Some(HOUR), Some(1)), Due::default(), "{f:?}");
        }
    }

    #[test]
    fn an_idle_session_sleeps_once_unselected_for_the_time() {
        let sessions = [idle_for(59), idle_for(60), idle_for(300)];
        assert_eq!(sleeps(&sessions, Some(HOUR), None), [1, 2]);
        assert!(sleeps(&sessions, None, None).is_empty(), "never");
        // Both a finished turn and nothing yet are restful.
        let done = Facts { state: Done, ..idle_for(90) };
        assert_eq!(sleeps(&[done], Some(HOUR), None), [0]);
    }

    #[test]
    fn only_a_restful_session_sleeps() {
        let long = idle_for(600);
        let not = [
            Facts { state: Working, ..long },
            Facts { state: Needs, ..long },
            Facts { state: Exited, ..long },
            Facts { state: AgentState::NotStarted, ..long },
            Facts { agent: true, ..long },
            Facts { selected: true, ..long },
            Facts { away: true, ..long },
            Facts { reaping: true, ..long },
            Facts { settled: false, ..long },
            Facts { running: false, ..long },
            // Its CLI still runs tasks its last turn started: work under way, as a turn is.
            Facts { background: true, ..long },
        ];
        for f in not {
            assert!(sleeps(&[f], Some(HOUR), Some(1)).is_empty(), "{f:?}");
        }
        // A draft in its prompt is the usage limit's to spare, not the time's or the cap's.
        let draft = Facts { draft: true, ..long };
        assert_eq!(sleeps(&[draft], Some(HOUR), None), [0]);
        assert_eq!(sleeps(&[draft, long], None, Some(1)), [0]);
    }

    /// At its CLI's usage limit, a session the user hasn't asked for stops once its turn has
    /// ended: at once, with both sleep settings off, an agent and the selected one too, and in
    /// the cap's grace. What the sleep path leaves alone otherwise, it leaves alone here.
    #[test]
    fn at_the_usage_limit_every_session_whose_turn_ended_stops() {
        let held = |f: Facts| Facts { held: true, ..f };
        let now = idle_for(0);
        let s = [
            held(now),
            held(Facts { state: Done, ..now }),
            held(Facts { agent: true, ..now }),
            held(Facts { selected: true, ..now }),
            held(Facts { fresh: true, ..now }),
            // Another CLI's, or one the user asked for: not held.
            now,
            Facts { agent: true, ..now },
        ];
        assert_eq!(sleeps(&s, None, None), [0, 1, 2, 3, 4]);
        assert_eq!(sleeps(&s, Some(HOUR), None), [0, 1, 2, 3, 4]);
        // A turn that's running finishes, a question waits for its answer, and nothing is
        // stopped that's elsewhere, on its way out, ended, or too new to tell its work by.
        let not = [
            Facts { state: Working, ..now },
            Facts { state: Needs, ..now },
            Facts { state: Exited, ..now },
            Facts { state: AgentState::NotStarted, ..now },
            Facts { away: true, ..now },
            Facts { reaping: true, ..now },
            Facts { settled: false, ..now },
            Facts { running: false, ..now },
            // Tasks its turn left running in its CLI finish first, as the turn would have; and
            // what the user typed into it and hasn't sent isn't lost to the limit.
            Facts { background: true, ..now },
            Facts { draft: true, ..now },
        ];
        for f in not {
            assert!(sleeps(&[held(f)], None, None).is_empty(), "{f:?}");
            assert!(sleeps(&[held(f)], Some(HOUR), Some(1)).is_empty(), "{f:?}");
        }
        // On its way out from the turn's end, before it has settled: what `taskman wake` goes
        // by. Not one that waits for its tasks, has a draft, or isn't held.
        assert!(held(Facts { settled: false, ..now }).going() && held(now).going());
        assert!(!held(Facts { background: true, ..now }).going());
        assert!(!held(Facts { draft: true, ..now }).going());
        assert!(!now.going() && !held(Facts { state: Working, ..now }).going());
        // With the time and the cap it's one list, each session once. The cap is met from the
        // sessions the limit leaves, by how long they've been unselected: three stay, so a cap
        // of two takes one more, not the two it would by counting those already going.
        let s = [held(idle_for(90)), idle_for(5), idle_for(40), held(idle_for(1)), idle_for(10)];
        assert_eq!(sleeps(&s, Some(HOUR), None), [0, 3]);
        assert_eq!(sleeps(&s, None, Some(4)), [0, 3]);
        assert_eq!(sleeps(&s, None, Some(3)), [0, 3]);
        assert_eq!(sleeps(&s, None, Some(2)), [0, 2, 3]);
        assert_eq!(sleeps(&s, None, Some(1)), [0, 2, 3, 4]);
        // One the limit stops that work under it keeps up is still running, for hours perhaps:
        // the cap counts it, and takes one more from the rest. It stays on the list, to be
        // looked at again.
        let busy = |f: Facts| Facts { busy: true, ..held(f) };
        let s = [busy(idle_for(90)), idle_for(5), idle_for(40)];
        assert_eq!(sleeps(&s, None, Some(2)), [0, 2]);
        assert_eq!(sleeps(&s, None, Some(3)), [0]);
        let s = [held(idle_for(90)), idle_for(5), idle_for(40)];
        assert_eq!(sleeps(&s, None, Some(2)), [0], "one that's going isn't counted");
        // An ended session is let go of by the time alone, held or not.
        let ended = held(ended_for(600));
        assert_eq!(due(&[ended], None, None), Due::default());
        assert_eq!(due(&[ended], Some(HOUR), None), Due { sleep: vec![], release: vec![0] });
    }

    #[test]
    fn past_the_cap_the_longest_unselected_sleep_first() {
        // Five running; three allowed: the two idle longest go, whatever the time.
        let s = [idle_for(5), idle_for(40), idle_for(10), idle_for(20), idle_for(1)];
        assert_eq!(sleeps(&s, None, Some(3)), [1, 3]);
        assert!(sleeps(&s, None, Some(5)).is_empty());
        assert!(sleeps(&s, None, None).is_empty());
        // The time and the cap together are one list, each session once.
        assert_eq!(sleeps(&s, Some(Duration::from_secs(30 * 60)), Some(3)), [1, 3]);
        assert_eq!(sleeps(&s, Some(Duration::from_secs(15 * 60)), Some(4)), [1, 3]);
        // Sessions that can't sleep count as running but are never picked.
        let mut s = s.to_vec();
        s[1].state = Working;
        s[3].selected = true;
        assert_eq!(sleeps(&s, None, Some(3)), [0, 2]);
    }

    #[test]
    fn past_the_cap_a_session_with_no_turn_yet_is_left_for_a_while() {
        // An agent and a working session fill the cap of two; the third just started and waits
        // for its first message.
        let agent = Facts { agent: true, ..idle_for(30) };
        let working = Facts { state: Working, ..idle_for(30) };
        let fresh = |mins| Facts { fresh: true, ..idle_for(mins) };
        assert!(sleeps(&[agent, working, fresh(1)], None, Some(2)).is_empty());
        assert!(sleeps(&[agent, working, fresh(9)], None, Some(2)).is_empty());
        // Not for good: past the grace it's picked as any other.
        assert_eq!(sleeps(&[agent, working, fresh(10)], None, Some(2)), [2]);
        // One that has had a turn is picked at once, as before.
        assert_eq!(sleeps(&[agent, working, idle_for(1)], None, Some(2)), [2]);
        // The cap takes the next oldest rather than the fresh one.
        assert_eq!(sleeps(&[fresh(1), idle_for(0), idle_for(5)], None, Some(1)), [1, 2]);
        // The time setting still applies to it.
        assert_eq!(sleeps(&[fresh(60)], Some(HOUR), None), [0]);
    }

    #[test]
    fn the_cap_counts_only_what_runs() {
        let mut s = vec![idle_for(5), idle_for(40), idle_for(10)];
        s[2].running = false;
        assert_eq!(sleeps(&s, None, Some(2)), [] as [usize; 0]);
        assert_eq!(sleeps(&s, None, Some(1)), [1]);
    }

    #[test]
    fn new_descendants_are_work_in_progress() {
        let base: HashSet<u32> = [10, 11].into();
        assert!(!working(Some(&base), &[10, 11].into()));
        assert!(!working(Some(&base), &[10].into()), "a server that ended is no work");
        assert!(working(Some(&base), &[10, 11, 12].into()));
        assert!(working(Some(&base), &[12].into()));
        assert!(!working(Some(&HashSet::new()), &HashSet::new()));
        assert!(working(None, &HashSet::new()), "no baseline, no certainty");
    }

    #[test]
    fn settling_is_short_when_the_setting_is() {
        assert_eq!(settle(Some(HOUR)), SETTLE);
        assert_eq!(settle(None), SETTLE);
        assert_eq!(settle(Some(Duration::from_secs(8))), Duration::from_secs(2));
        assert_eq!(recheck(Some(HOUR)), RECHECK);
        assert_eq!(recheck(None), RECHECK);
        assert_eq!(recheck(Some(Duration::from_secs(8))), Duration::from_secs(4));
    }

    #[test]
    fn the_settings_read_back_as_written() {
        let words: Vec<_> = AFTER.iter().map(|a| after_label(*a)).collect();
        assert_eq!(words, ["15 min", "30 min", "1 hour", "2 hours", "4 hours", "never"]);
        assert_eq!(after_label(Some(90)), "90 s");
        assert_eq!(after_label(Some(120)), "2 min");
        assert_eq!(cap_label(None), "no limit");
        assert_eq!(cap_label(Some(4)), "4 sessions");
        // A value set by hand in the config file stays choosable.
        assert_eq!(after_choices(Some(5)).last(), Some(&Some(5)));
        assert_eq!(after_choices(Some(3600)).len(), AFTER.len());
        assert_eq!(cap_choices(Some(7)).last(), Some(&Some(7)));
        // No two presets share a label, or the field couldn't tell them apart.
        let all: HashSet<_> = words.iter().collect();
        assert_eq!(all.len(), words.len());
    }
}
