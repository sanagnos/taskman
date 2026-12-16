//! `prefix W`: the needs-you view. The sidebar lists the sessions waiting on the user, as `prefix
//! w` does, and the pane shows one of them, live, with its panels, as it shows when selected:
//! every key goes to that session and no other, so its prompt is answered there, by its CLI, with
//! the choices it offers. The selection stays where it was, which is where `prefix W` returns to.
//!
//! A session that comes to be shown takes no keys until the keyboard has been quiet for a moment
//! (`ASK_ARMS`, or `PICK_ARMS` for one the user picked): each key or paste dropped meanwhile starts
//! the wait again. So what was typed for the last one, or right after `prefix W`, can't land in a
//! prompt not seen yet, however long the typing goes on. Once the shown one stops waiting
//! (answered here or in its own pane, moved on, ended or closed), the next one takes its place.

use super::{ASK_ARMS, App, Id, Mode};
use crate::keys;
use crossterm::event::{KeyCode, KeyEvent};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How long a session the user picked (`prefix ↑/↓`, a click) takes no keys: shorter than
/// `ASK_ARMS`, since the user chose it, but enough that a key typed with the pick lands nowhere.
pub const PICK_ARMS: Duration = Duration::from_millis(500);

/// The view while it's open; its rows are worked out from the sessions each time, so they follow
/// the hooks as they arrive.
#[derive(Clone, Debug)]
pub struct Answer {
    /// The session shown, by id, as rows move while sessions come and go. None once none waits.
    pub shown: Option<Id>,
    /// Its row when last seen there, where the next one is taken from once it leaves.
    pub at: usize,
    /// Until when keys are dropped: None once they reach the session.
    pub arming: Option<Instant>,
    /// How long the keyboard must be quiet before they do: `ASK_ARMS`, or `PICK_ARMS`.
    pub hold: Duration,
    /// The user chose the session shown: picked it (`prefix ↑/↓`, a click) or sent it a key or a
    /// paste. One that showed by itself may not set the clipboard (`sync_clipboard_owner`), and
    /// one running in another terminal gives way to one that can be answered.
    pub chosen: bool,
    /// The list's row at the top of the sidebar, and the shown row last scrolled into view: the
    /// list scrolls to the shown one only when that changes, so the wheel's scroll stays.
    pub top: usize,
    pub scrolled_to: Option<usize>,
}

impl Answer {
    /// The view showing `shown`, row `at`, taking keys `arms` from now.
    fn showing(shown: Option<Id>, at: usize, arms: Duration) -> Answer {
        let arming = shown.is_some().then(|| Instant::now() + arms);
        Answer { shown, at, arming, hold: arms, chosen: false, top: 0, scrolled_to: None }
    }
}

/// The row to show from `at` on (the one that took the place of a row gone, or the first), given
/// whether each row's session runs here and so can take keys: the first from there that can,
/// else the first above it that can, else the row at `at` (or the last). A session running in
/// another terminal shows only when no other can be answered.
pub fn row_to_show(at: usize, live: &[bool]) -> Option<usize> {
    let at = at.min(live.len().checked_sub(1)?);
    (at..live.len()).chain(0..at).find(|&r| live[r]).or(Some(at))
}

impl App {
    fn id_of(&self, i: usize) -> Id {
        let t = &self.tickets[i].t;
        (t.repo.clone(), t.key.clone())
    }

    /// Whether session `i` runs here, so keys can reach it.
    fn runs_here(&self, i: usize) -> bool {
        self.tickets[i].session.as_ref().is_some_and(|s| !s.exited())
    }

    /// Which of `rows` to show from row `at` on (`row_to_show`).
    fn row_from(&self, rows: &[usize], at: usize) -> Option<usize> {
        let live: Vec<bool> = rows.iter().map(|&i| self.runs_here(i)).collect();
        row_to_show(at, &live)
    }

    /// `prefix W`: opens the view, or closes it, back where you were.
    pub(super) fn toggle_answer(&mut self) {
        if matches!(self.mode, Mode::Answer(_)) {
            self.mode = Mode::Normal;
            return;
        }
        let rows = self.queue();
        let Some(row) = self.row_from(&rows, 0) else {
            self.say_nothing_waits();
            return;
        };
        // Armed as one that shows by itself: `prefix W 1` typed in one go answers nothing unseen.
        let shown = self.id_of(rows[row]);
        self.mode = Mode::Answer(Box::new(Answer::showing(Some(shown), row, ASK_ARMS)));
        self.selection = None;
        self.to_live(rows[row]);
    }

    /// The index of the session the view shows, while it's open and shows one.
    pub fn answer_shown(&self) -> Option<usize> {
        match &self.mode {
            Mode::Answer(_) => self.in_view(),
            _ => None,
        }
    }

    /// Whether the view's keys reach the session it shows: one shows, it runs here, and it's
    /// armed.
    pub fn answer_takes_keys(&self) -> bool {
        let Mode::Answer(q) = &self.mode else { return false };
        q.arming.is_none()
            && self
                .answer_shown()
                .and_then(|i| self.tickets[i].session.as_ref())
                .is_some_and(|s| !s.exited())
    }

    /// How long until the session shown takes keys, for the event loop's wait (`tick_in`): its
    /// footer says so then.
    pub(super) fn answer_arms_in(&self) -> Option<Duration> {
        let Mode::Answer(q) = &self.mode else { return None };
        q.arming.map(|t| t.saturating_duration_since(Instant::now()))
    }

    /// Keeps the view on the sessions as they are: once the one shown no longer waits, the next
    /// one takes its place, armed; and the keys reach the shown one once it's armed. From `tick`,
    /// and before a key or a paste is let through.
    pub(super) fn follow_answer(&mut self) {
        let Mode::Answer(q) = &self.mode else { return };
        let rows = self.queue();
        let shown = q.shown.as_ref().and_then(|(repo, key)| self.find_ticket(repo, key));
        let mut changed = false;
        let at = shown.and_then(|i| rows.iter().position(|&r| r == i));
        // Running in another terminal, shown only as none here waited: one here that starts
        // waiting takes its place, held as any that shows by itself.
        let here = (at.is_some() && !q.chosen && shown.is_some_and(|i| !self.runs_here(i)))
            .then(|| self.row_from(&rows, 0))
            .flatten()
            .filter(|&r| self.runs_here(rows[r]));
        let next = match (at, here) {
            (Some(_), Some(row)) => {
                self.to_live(rows[row]);
                Some(Answer::showing(Some(self.id_of(rows[row])), row, ASK_ARMS))
            }
            (Some(at), None) => (at != q.at).then(|| Answer { at, ..(**q).clone() }),
            // Gone from the list: the next one shows, or none once none waits.
            (None, _) if q.shown.is_some() || !rows.is_empty() => {
                let row = self.row_from(&rows, q.at);
                let id = row.map(|r| self.id_of(rows[r]));
                if let Some(r) = row {
                    self.to_live(rows[r]);
                }
                Some(Answer {
                    scrolled_to: None,
                    ..Answer::showing(id, row.unwrap_or(0), ASK_ARMS)
                })
            }
            (None, _) => None,
        };
        let Mode::Answer(q) = &mut self.mode else { return };
        if let Some(next) = next {
            let top = q.top;
            **q = Answer { top, ..next };
            changed = true;
        }
        if q.arming.is_some_and(|t| Instant::now() >= t) {
            q.arming = None;
            changed = true;
        }
        if changed {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// Shows row `row` of the list, which the user picked.
    pub(super) fn answer_pick(&mut self, row: usize) {
        let rows = self.queue();
        let Some(&i) = rows.get(row) else { return };
        if self.answer_shown() == Some(i) {
            return;
        }
        let id = self.id_of(i);
        if let Mode::Answer(q) = &mut self.mode {
            let top = q.top;
            **q = Answer { top, chosen: true, ..Answer::showing(Some(id), row, PICK_ARMS) };
        }
        self.to_live(i);
    }

    fn answer_step(&mut self, delta: isize) {
        let Mode::Answer(q) = &self.mode else { return };
        let last = self.queue().len().saturating_sub(1);
        let row = q.at.saturating_add_signed(delta).min(last);
        self.answer_pick(row);
    }

    pub(super) fn answer_key(&mut self, key: KeyEvent) {
        self.follow_answer();
        let prefix = keys::prefix();
        if self.prefix {
            self.prefix = false;
            match key.code {
                // The prefix twice, `prefix Tab` and the rest: see below.
                _ if prefix.matches(&key) => {
                    self.mode = Mode::Normal;
                    self.command(key);
                }
                KeyCode::Up => self.answer_step(-1),
                KeyCode::Down => self.answer_step(1),
                KeyCode::Char('W') => self.mode = Mode::Normal,
                KeyCode::Enter => {
                    let shown = self.answer_shown();
                    self.mode = Mode::Normal;
                    if let Some(i) = shown {
                        self.select(i);
                        self.to_live(i);
                    }
                }
                KeyCode::Esc => {}
                // `prefix a` types the prefix's own key, as in the pane.
                KeyCode::Char('a') => {
                    if self.keys_held() {
                        return;
                    }
                    if let Some(i) = self.answer_shown()
                        && self.answer_takes_keys()
                        && let Some(s) = self.tickets[i].session.as_ref()
                    {
                        s.reset_scroll();
                        if !s.write(&[prefix.byte()]) {
                            self.warn(super::input::NOT_SENT);
                        }
                    }
                }
                // Any other command leaves the view first, so it acts on the selection.
                _ => {
                    self.mode = Mode::Normal;
                    self.command(key);
                }
            }
            return;
        }
        if prefix.matches(&key) {
            self.prefix = true;
            return;
        }
        self.answer_type(&key);
    }

    /// Whether keys are being held, the session shown not armed yet; if so, the key or paste this
    /// is asked for is dropped and the wait starts again, so the session takes keys only after a
    /// pause, never in the middle of typing that began before it showed.
    fn keys_held(&mut self) -> bool {
        let Mode::Answer(q) = &mut self.mode else { return false };
        if q.arming.is_none() {
            return false;
        }
        q.arming = Some(Instant::now() + q.hold);
        true
    }

    /// Notes that the user chose the session shown, by sending it something.
    fn chose(&mut self) {
        if let Mode::Answer(q) = &mut self.mode {
            q.chosen = true;
        }
    }

    /// Types `key` into the session shown, once it's armed; dropped otherwise.
    fn answer_type(&mut self, key: &KeyEvent) {
        let Some(i) = self.answer_shown() else { return };
        if self.keys_held() {
            return;
        }
        // Only a key that reached it chooses it: one running elsewhere stays unchosen, so it still
        // gives way to one that can be answered here.
        if self.type_into(i, key) {
            self.chose();
        } else {
            let tv = &self.tickets[i];
            let name = tv.t.display().to_string();
            let p = keys::prefix();
            // Ended a moment ago, it leaves the list at the next status poll.
            self.warn(match tv.session {
                Some(_) => format!("Not sent: {name}'s session has ended"),
                None => format!("{name} isn't running here: {p} Enter goes to it"),
            });
        }
    }

    pub(super) fn answer_paste(&mut self, text: &str) {
        self.follow_answer();
        if self.answer_shown().is_none() || self.keys_held() {
            return;
        }
        if let Some(i) = self.answer_shown()
            && self.answer_takes_keys()
        {
            self.chose();
            self.paste_into_session(i, text);
        }
    }

    /// Whether the session shown may set the clipboard: once the user has chosen it, never one
    /// that a prompt of its own put on screen.
    pub(super) fn answer_may_copy(&self) -> bool {
        matches!(&self.mode, Mode::Answer(q) if q.chosen)
    }

    /// How the view names session `i`: its key, or ✦ and an agent's name, with its project's in
    /// front while another project has a ticket or agent by the same name (as session names are,
    /// `store::session_name`), since the list runs across projects and says where keys go.
    pub fn answer_name(&self, i: usize) -> String {
        let t = &self.tickets[i].t;
        let name = t.display();
        let clash = self.tickets.iter().any(|o| {
            o.t.repo != t.repo
                && o.t.agent.is_some() == t.agent.is_some()
                && o.t.display().eq_ignore_ascii_case(name)
        });
        if !clash {
            return if t.agent.is_some() { format!("✦ {name}") } else { t.key.clone() };
        }
        let session =
            crate::store::session_name(t, &self.projects, self.tickets.iter().map(|o| &o.t), &[]);
        match (&t.agent, session.rsplit_once('/')) {
            (None, _) => session,
            // Two projects by the same name have the same agent keys, which the session's name
            // tells apart (with the start of the folder's hash): its project part is used here.
            (Some(_), Some((project, _))) => format!("✦ {project}/{name}"),
            (Some(_), None) => {
                let project = self.project_of(t).map_or("", |p| self.projects[p].name.as_str());
                format!("✦ {project}/{name}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_row_is_the_one_that_took_the_place_of_the_one_gone() {
        assert_eq!(row_to_show(0, &[true, true, true]), Some(0));
        assert_eq!(row_to_show(2, &[true, true]), Some(1));
        assert_eq!(row_to_show(5, &[true]), Some(0));
        assert_eq!(row_to_show(0, &[]), None);
    }

    #[test]
    fn a_row_that_can_take_keys_shows_before_one_that_cant() {
        // From the row on, then from the top; none that can: the row itself.
        assert_eq!(row_to_show(0, &[false, true, true]), Some(1));
        assert_eq!(row_to_show(1, &[true, false, false]), Some(0));
        assert_eq!(row_to_show(1, &[false, false, true]), Some(2));
        assert_eq!(row_to_show(1, &[false, false]), Some(1));
        assert_eq!(row_to_show(3, &[false, false]), Some(1));
    }
}
