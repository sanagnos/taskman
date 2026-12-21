//! The Tiles layout (`Config::layout`), in place of the sidebar: three zoom levels, every project
//! as a tile, then one project's agents and tickets as cards, then one session at the full width.
//! Another way to see and pick the same sessions, not a model of its own: picking one by any key
//! or click (`App::select`) zooms into it, and Esc (or `prefix Esc` in a session) zooms out.
//!
//! The cursor on the tiles and cards is apart from the selected session: moving it starts no
//! session and marks nothing seen. A session is in front of the user only at the session level
//! (`App::shown`), so one that finishes while the user looks at the tiles stays news.

use super::answer::PICK_ARMS;
use super::hold::KeyHold;
use super::{ASK_ARMS, AgentState, App, Hit, Id, TicketView};
use crate::keys;
use crate::store::Layout;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Position, Rect};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long at most keys wait for the session the welcome screen's Enter started to show something,
/// so one that shows nothing can still be typed into.
const STARTS_WITHIN: Duration = Duration::from_secs(10);

/// How far in the Tiles layout is zoomed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Zoom {
    /// Every project, a tile each.
    #[default]
    All,
    /// One project's agents and tickets, a card each.
    Project,
    /// The selected session, with its panels, at the full width.
    Session,
}

/// Where the Tiles layout is. On `App` for the run only, never saved: it opens on every project.
#[derive(Clone, Debug, Default)]
pub struct Tiles {
    pub zoom: Zoom,
    /// The project under the cursor on every project's tiles, and the one zoomed into below.
    /// Clamped where it's read (`App::tile_project`), so a project removed can't leave it out.
    pub project: usize,
    /// The card under the cursor in a project: its place among the project's agents then
    /// tickets (`App::members`), clamped where it's read.
    pub card: usize,
    /// The grid's row at the top of its view, clamped as it's drawn.
    pub top: usize,
    /// The cursor moved since the last draw: the view scrolls, just enough to show it. A redraw
    /// alone keeps a scroll made with the wheel.
    pub follow: bool,
    /// The projects' grid's columns as last drawn, which ↑ and ↓ move by there.
    pub cols: usize,
    /// The cards' grid's columns as last drawn, which ↑ and ↓ move by there.
    pub card_cols: usize,
    /// What the cursor is on, by project and card rather than by place, so it stays on them
    /// when others are added or removed before them (`App::follow_cursor`).
    pinned: Option<(PathBuf, Option<(PathBuf, String)>)>,
    /// The tile or card the last click pointed at: a second click on it opens it.
    pointed: Option<Hit>,
    /// The keys and pastes a session opened from the tiles holds back, and whether a frame has
    /// shown it since: they go to it once it's been drawn and the keyboard quiet
    /// (`App::tiles_holds_key`).
    pub hold: KeyHold,
    pub hold_drawn: bool,
    /// The session the hold is for, when the welcome screen's Enter has just started it: keys wait
    /// for it to show something too, but no longer than this (`App::awaits_output`).
    pub(super) starting: Option<(Id, Instant)>,
    /// The tiles and cards drawn, where they're drawn, for clicks.
    pub hits: Vec<(Rect, Hit)>,
    /// The breadcrumb's levels drawn above a project or a session, for clicks.
    pub crumbs: Vec<(Rect, Zoom)>,
}

/// What a session counts as on a project's tile, as the footer and a folded project's header
/// count it. None for the quiet states the tiles leave out.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tally {
    /// ▲: asking the user something.
    Needs,
    /// The spinner: running a turn.
    Working,
    /// ●: a finished turn, or an end, the user hasn't looked at.
    Turn,
    /// ☾: asleep.
    Asleep,
}

/// What `tv` counts as on its project's tile: working as its card spins, then what wants the
/// user as the footer counts it (`needs_attention`: asking, or a turn or an end not looked at),
/// then asleep.
pub fn tally(tv: &TicketView) -> Option<Tally> {
    if tv.working() {
        return Some(Tally::Working);
    }
    if tv.needs_attention() {
        let asks = tv.status.state == AgentState::Needs;
        return Some(if asks { Tally::Needs } else { Tally::Turn });
    }
    (tv.away.is_none() && tv.asleep).then_some(Tally::Asleep)
}

/// A tile's counts of its sessions, by `tally`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Counts {
    pub needs: usize,
    pub working: usize,
    pub turn: usize,
    pub asleep: usize,
}

impl Counts {
    pub fn of<'a>(tvs: impl IntoIterator<Item = &'a TicketView>) -> Self {
        let mut c = Counts::default();
        for tv in tvs {
            match tally(tv) {
                Some(Tally::Needs) => c.needs += 1,
                Some(Tally::Working) => c.working += 1,
                Some(Tally::Turn) => c.turn += 1,
                Some(Tally::Asleep) => c.asleep += 1,
                None => {}
            }
        }
        c
    }
}

/// Of sessions `members`, the one a project's tile names: the one that has waited on the user
/// longest, else the first whose finished turn the user hasn't seen, else the first working.
/// None when all are quiet.
pub fn urgent(tickets: &[TicketView], members: &[usize]) -> Option<usize> {
    let of =
        |want: Tally| members.iter().copied().filter(move |&i| tally(&tickets[i]) == Some(want));
    let waiting: Vec<_> = of(Tally::Needs).map(|i| (i, tickets[i].status.waiting_since)).collect();
    super::queue::oldest_first(&waiting)
        .first()
        .copied()
        .or_else(|| of(Tally::Turn).next())
        .or_else(|| of(Tally::Working).next())
}

/// Each cell's row and column in a grid `cols` wide, of `sections` laid one after another, each
/// starting a row of its own: a project's agents, then its tickets.
pub fn cells(sections: &[usize], cols: usize) -> Vec<(usize, usize)> {
    let cols = cols.max(1);
    let mut out = Vec::new();
    let mut row = 0;
    for &n in sections {
        out.extend((0..n).map(|k| (row + k / cols, k % cols)));
        row += n.div_ceil(cols);
    }
    out
}

/// Where an arrow key moves the cursor from cell `at` in that grid: ← and → along the cells, ↑
/// and ↓ to the row above or below, to the same column or the row's last. It stays where nothing
/// is.
pub fn moved(at: usize, sections: &[usize], cols: usize, code: KeyCode) -> usize {
    let cells = cells(sections, cols);
    let Some(&(row, col)) = cells.get(at) else { return 0 };
    let to_row = |r: usize| {
        let in_row = cells.iter().enumerate().filter(|(_, c)| c.0 == r);
        let best = in_row.take_while(|(_, c)| c.1 <= col).last();
        best.or_else(|| cells.iter().enumerate().find(|(_, c)| c.0 == r)).map(|(i, _)| i)
    };
    let to = match code {
        KeyCode::Left | KeyCode::Char('h') => at.checked_sub(1),
        KeyCode::Right | KeyCode::Char('l') => Some(at + 1).filter(|&i| i < cells.len()),
        KeyCode::Up | KeyCode::Char('k') => row.checked_sub(1).and_then(to_row),
        KeyCode::Down | KeyCode::Char('j') => to_row(row + 1),
        KeyCode::Home => Some(0),
        KeyCode::End => cells.len().checked_sub(1),
        _ => None,
    };
    to.unwrap_or(at)
}

impl App {
    pub fn tiled(&self) -> bool {
        self.config.layout == Layout::Tiles
    }

    /// The level the Tiles layout shows; None in the sidebar layout. A session only with one to
    /// show, else the project's cards.
    pub fn zoom(&self) -> Option<Zoom> {
        if !self.tiled() {
            return None;
        }
        let mut zoom = self.tiles.zoom;
        if zoom == Zoom::Session && self.tickets.is_empty() {
            zoom = Zoom::Project;
        }
        if zoom == Zoom::Project && self.projects.is_empty() {
            zoom = Zoom::All;
        }
        Some(zoom)
    }

    /// Whether the session the tiles hid and that's now shown, by opening it or by switching to
    /// the sidebar layout, still holds keys back (`tiles_holds_key`), without counting this as a
    /// key: for the wheel, which a CLI that asked for the mouse would take as input.
    pub(super) fn tiles_held(&mut self) -> bool {
        if self.session_hidden() || self.holds_another() {
            return false;
        }
        if self.tiles.hold_drawn {
            self.tiles.hold.settle();
        }
        self.tiles.hold.held()
    }

    /// Whether a key or paste for the session the tiles hid and that's now shown is dropped: until
    /// a frame has shown it and the keyboard has been quiet for `PICK_ARMS`, as for one picked in
    /// the needs-you view, what's typed was typed ahead, at the tiles (an Enter above all, which
    /// would answer the prompt of the session that needs you). Each one dropped starts the wait
    /// again (`KeyHold`), and the footer says why, once. In either layout: `prefix L` from the
    /// tiles shows the session too, and keeps a hold under way.
    pub(super) fn tiles_holds_key(&mut self) -> bool {
        if !self.tiles_held() || !self.tiles.hold.hold_key() {
            return false;
        }
        let held = match self.awaits_output() {
            true => "Keys ignored: the session is still starting",
            false => "Keys held a moment: the session just opened",
        };
        if self.toast.as_ref().is_none_or(|t| t.msg != held) {
            self.warn(held);
        }
        true
    }

    /// Whether the hold is for the session the welcome screen's Enter started and another is on
    /// screen, whose keys it leaves alone.
    fn holds_another(&self) -> bool {
        let shown = |(repo, key): &Id| self.viewed().is_some_and(|tv| tv.t.is(repo, key));
        self.tiles.starting.as_ref().is_some_and(|(id, _)| !shown(id))
    }

    /// Whether the session on screen is the one the welcome screen's Enter started, still to show
    /// anything: a key typed now would wait in its terminal, and could answer its first question
    /// before that's on screen. Over once it ends or can't start, and after `STARTS_WITHIN`.
    pub fn awaits_output(&self) -> bool {
        !self.tiles.hold_drawn
            && !self.holds_another()
            && self.tiles.starting.as_ref().is_some_and(|(_, by)| Instant::now() < *by)
            && self.viewed().is_some_and(|tv| match &tv.session {
                Some(s) => !s.exited() && s.blank(),
                None => tv.end.is_none() && tv.lock_error.is_none() && tv.gone.is_none(),
            })
    }

    /// A frame shows the session: the wait for a quiet keyboard counts from the first that does,
    /// or for the welcome screen's, from the first that shows something of it.
    pub(crate) fn session_drawn(&mut self) {
        if !self.tiles.hold_drawn && !self.holds_another() && !self.awaits_output() {
            self.tiles.hold_drawn = true;
            self.tiles.hold.restart();
        }
    }

    /// The selected session comes into sight, from behind the tiles or the welcome screen: keys
    /// wait for it to be drawn and the keyboard quiet for `quiet` (`tiles_holds_key`).
    pub(super) fn arm_hold(&mut self, quiet: Duration) {
        // Zoomed out of and back into, the welcome screen's is held as it was until it's drawn.
        let selected = self.selected().map(|tv| (&tv.t.repo, &tv.t.key));
        let starting = self.tiles.starting.as_ref();
        if !self.tiles.hold_drawn && starting.is_some_and(|((r, k), _)| selected == Some((r, k))) {
            return;
        }
        self.tiles.starting = None;
        self.tiles.hold = KeyHold::from_now(quiet);
        self.tiles.hold_drawn = false;
    }

    /// The welcome screen's Enter started the selected session: what's typed next waits for it to
    /// show something and the keyboard quiet for `ASK_ARMS`. That's as long as a dialog that opens
    /// by itself waits: a held key repeats only after most of a second on some desktops, and the
    /// CLI may ask to trust the folder.
    pub(super) fn hold_first(&mut self) {
        self.arm_hold(ASK_ARMS);
        let id = self.selected().map(|tv| (tv.t.repo.clone(), tv.t.key.clone()));
        self.tiles.starting = id.map(|id| (id, Instant::now() + STARTS_WITHIN));
    }

    /// The view changed level or project: what was drawn for clicks is another view's, and a
    /// click handled before the next frame must find none of it.
    fn view_changed(&mut self) {
        self.tiles.hits.clear();
        self.tiles.crumbs.clear();
        self.tiles.pointed = None;
    }

    /// The Tiles layout shows the projects or a project's cards, not the selected session.
    pub fn session_hidden(&self) -> bool {
        matches!(self.zoom(), Some(Zoom::All | Zoom::Project))
    }

    /// Whether session `i` is in front of the user (`App::in_view`). What one out of view shows
    /// is news.
    pub fn shown(&self, i: usize) -> bool {
        self.in_view() == Some(i)
    }

    /// The project under the tiles' cursor, or zoomed into.
    /// Whether a first click pointed at the tile or card the cursor is on, so a second click (or
    /// Enter) opens it: the footer says so.
    pub fn pointed_at_cursor(&self) -> bool {
        match self.tiles.pointed {
            Some(Hit::Project(p)) => {
                self.zoom() == Some(Zoom::All) && self.tile_project() == Some(p)
            }
            Some(Hit::Ticket(i)) => {
                self.zoom() == Some(Zoom::Project) && self.tile_card() == Some(i)
            }
            None => false,
        }
    }

    pub fn tile_project(&self) -> Option<usize> {
        let last = self.projects.len().checked_sub(1)?;
        Some(self.tiles.project.min(last))
    }

    /// The zoomed-into project's agents and its tickets, as its cards show them.
    pub fn tile_cards(&self) -> (Vec<usize>, Vec<usize>) {
        let members = self.tile_project().map(|p| self.members(p)).unwrap_or_default();
        members.into_iter().partition(|&i| self.tickets[i].t.agent.is_some())
    }

    /// The card under the cursor, as an index into `tickets`.
    pub fn tile_card(&self) -> Option<usize> {
        let (agents, tickets) = self.tile_cards();
        let all: Vec<usize> = agents.into_iter().chain(tickets).collect();
        all.get(self.tiles.card.min(all.len().saturating_sub(1))).copied()
    }

    /// Puts the cursor on the selected session's project and card.
    fn point_at_selected(&mut self) {
        let Some(p) = self.tickets.get(self.sel).and_then(|tv| self.project_of(&tv.t)) else {
            return;
        };
        self.tiles.project = p;
        let (agents, tickets) = self.tile_cards();
        let at = agents.into_iter().chain(tickets).position(|i| i == self.sel);
        self.tiles.card = at.unwrap_or(0);
        self.tiles.follow = true;
        self.pin_cursor();
    }

    /// Notes what the cursor is on, for `follow_cursor`.
    fn pin_cursor(&mut self) {
        // Its place as read (`tile_card` clamps it), so `follow_cursor` sees no move in a clamp.
        let (agents, tickets) = self.tile_cards();
        self.tiles.card = self.tiles.card.min((agents.len() + tickets.len()).saturating_sub(1));
        let project = self.tile_project().map(|p| self.projects[p].repo.clone());
        let card = self
            .tile_card()
            .map(|i| (self.tickets[i].t.repo.clone(), self.tickets[i].t.key.clone()));
        self.tiles.pinned = project.map(|p| (p, card));
    }

    /// Puts the cursor back on the project and card it was on, which projects, agents or tickets
    /// added or removed before them would move it off; where they're gone, it keeps its place and
    /// is on what's there now. A click pointing at one, by its place, is forgotten either way.
    pub(crate) fn follow_cursor(&mut self) {
        // Every frame calls it, so it allocates nothing while nothing moved.
        let this = &*self;
        let Some((repo, card)) = &this.tiles.pinned else { return };
        let Some(p) = this.projects.iter().position(|pr| &pr.repo == repo) else {
            self.tiles.pointed = None;
            self.pin_cursor();
            return;
        };
        let at = card.as_ref().and_then(|(repo, key)| {
            // The project's cards in `members` order: its agents, then its tickets.
            let ours = |agent: bool| {
                this.tickets.iter().filter(move |tv| {
                    tv.t.agent.is_some() == agent && this.project_of(&tv.t) == Some(p)
                })
            };
            ours(true).chain(ours(false)).position(|tv| tv.t.is(repo, key))
        });
        let gone = card.is_some() && at.is_none();
        if p != self.tiles.project || at.is_some_and(|at| at != self.tiles.card) || gone {
            self.tiles.pointed = None;
        }
        self.tiles.project = p;
        if let Some(at) = at {
            self.tiles.card = at;
        }
        if gone {
            self.pin_cursor();
        }
    }

    /// At start: the cursor on the selected session's project, as Tiles opens on every project.
    pub(super) fn tiles_at_start(&mut self) {
        self.point_at_selected();
    }

    /// Opens the layout given, as Settings or `prefix L` asks. Tiles opens on every project,
    /// the cursor on the selected session's.
    pub(crate) fn set_layout(&mut self, layout: Layout) {
        if layout == self.config.layout {
            return;
        }
        let was_hidden = self.session_hidden();
        self.config.layout = layout;
        // The sidebar shows the session the tiles hid: keys typed on are held as when opening it.
        if was_hidden && !self.session_hidden() {
            self.arm_hold(PICK_ARMS);
        }
        self.view_changed();
        // Neither layout draws the other's click targets: a click must not find them.
        self.sidebar_hits.clear();
        self.drag = None;
        if layout == Layout::Tiles {
            self.point_at_selected();
            self.tiles.zoom = Zoom::All;
            self.tiles.top = 0;
        }
        // The pane's size and what's under the pointer change.
        self.selection = None;
    }

    /// `prefix L`: the other layout, saved as the one to open with.
    pub(super) fn switch_layout(&mut self) {
        let other = if self.tiled() { Layout::Sidebar } else { Layout::Tiles };
        self.set_layout(other);
        self.save_config();
        let p = keys::prefix();
        self.toast(match other {
            Layout::Tiles => format!("Tiles · Enter zooms in, Esc out · {p} L for the sidebar"),
            Layout::Sidebar => format!("Sidebar · {p} L for tiles"),
        });
    }

    /// The selected session was picked (`select`, or one just added): in Tiles, it's shown.
    pub(super) fn zoom_to_selected(&mut self) {
        if !self.tiled() || self.tickets.get(self.sel).is_none() {
            return;
        }
        if self.session_hidden() {
            self.arm_hold(PICK_ARMS);
        }
        self.tiles.zoom = Zoom::Session;
        self.view_changed();
        self.point_at_selected();
        // In front of the user now, as `select` has a session it picks.
        let tv = &mut self.tickets[self.sel];
        tv.status.seen = true;
        tv.new = false;
        // Its comments are read once it's in front of the user (`select`).
        if self.mark_selected() {
            self.save();
        }
    }

    /// Enter on a tile or card: into the project, or into the session.
    pub(super) fn zoom_in(&mut self) {
        match self.zoom() {
            Some(Zoom::All) if self.tile_project().is_some() => {
                let p = self.tile_project();
                if p != self.tickets.get(self.sel).and_then(|tv| self.project_of(&tv.t)) {
                    self.tiles.card = 0;
                } else {
                    self.point_at_selected();
                }
                self.tiles.zoom = Zoom::Project;
                self.tiles.top = 0;
                self.tiles.follow = true;
                self.view_changed();
                self.pin_cursor();
            }
            Some(Zoom::Project) => match self.tile_card() {
                Some(i) => {
                    self.select(i);
                    self.to_live(i);
                }
                None => {
                    let p = keys::prefix();
                    self.toast(format!("No agents or tickets here yet: {p} n adds one"));
                }
            },
            _ => {}
        }
    }

    /// Esc on the cards, or `prefix Esc` in a session: a level out, the cursor on where it was.
    pub(super) fn zoom_out(&mut self) {
        match self.zoom() {
            Some(Zoom::Session) => {
                self.point_at_selected();
                self.tiles.zoom = Zoom::Project;
                self.tiles.top = 0;
                self.selection = None;
            }
            Some(Zoom::Project) => {
                self.tiles.zoom = Zoom::All;
                self.tiles.top = 0;
                self.tiles.follow = true;
            }
            _ => {}
        }
        self.view_changed();
    }

    /// The selected session `i`, in project `p`, was just closed: in Tiles, its project's cards
    /// show, rather than the session that's selected in its place.
    pub(super) fn closed_shown(&mut self, p: Option<usize>) {
        if self.zoom() != Some(Zoom::Session) {
            return;
        }
        self.tiles.zoom = Zoom::Project;
        self.tiles.project = p.unwrap_or(0);
        self.tiles.card = 0;
        self.tiles.top = 0;
        self.view_changed();
        self.pin_cursor();
    }

    /// The project of the session shown was just deleted: every project shows, rather than the
    /// session that's selected in its place.
    pub(super) fn deleted_shown(&mut self) {
        self.tiles.zoom = Zoom::All;
        self.tiles.top = 0;
        self.tiles.follow = true;
        self.view_changed();
        self.pin_cursor();
    }

    /// A key on the tiles or cards, which no session is shown to take: arrows move, Enter zooms
    /// in, Esc out. With nothing added yet, the keys that add something work without the prefix,
    /// as in the sidebar layout.
    pub(super) fn tiles_key(&mut self, key: KeyEvent) {
        self.follow_cursor();
        self.tiles.pointed = None;
        match key.code {
            KeyCode::Enter => self.zoom_in(),
            KeyCode::Esc => self.zoom_out(),
            code => {
                let all = self.zoom() == Some(Zoom::All);
                let (at, sections) = if all {
                    (self.tile_project().unwrap_or(0), vec![self.projects.len()])
                } else {
                    let (agents, tickets) = self.tile_cards();
                    let n = agents.len() + tickets.len();
                    (self.tiles.card.min(n.saturating_sub(1)), vec![agents.len(), tickets.len()])
                };
                let cols = if all { self.tiles.cols } else { self.tiles.card_cols };
                let to = moved(at, &sections, cols, code);
                if to != at {
                    if all {
                        self.tiles.project = to;
                    } else {
                        self.tiles.card = to;
                    }
                    self.tiles.follow = true;
                    self.pin_cursor();
                } else if self.tickets.is_empty() {
                    self.empty_key(code);
                }
            }
        }
    }

    /// The wheel over the tiles or cards: a row of them at a time.
    pub(super) fn tiles_wheel(&mut self, up: bool) {
        self.tiles.top = if up { self.tiles.top.saturating_sub(1) } else { self.tiles.top + 1 };
    }

    /// A click in the Tiles layout: on a level of the breadcrumb, out to it; on a tile or card,
    /// the cursor to it, or into it when the last click was on it too. True when it was on one.
    pub(super) fn tiles_click(&mut self, pos: Position) -> bool {
        self.follow_cursor();
        if let Some(&(_, zoom)) = self.tiles.crumbs.iter().find(|(r, _)| r.contains(pos)) {
            while self.zoom().is_some_and(|z| z != zoom && z != Zoom::All) {
                self.zoom_out();
            }
            return true;
        }
        if !self.session_hidden() {
            return false;
        }
        let Some(&(_, hit)) = self.tiles.hits.iter().find(|(r, _)| r.contains(pos)) else {
            return false;
        };
        match hit {
            Hit::Project(p) => self.tiles.project = p,
            Hit::Ticket(i) => {
                let (agents, tickets) = self.tile_cards();
                if let Some(at) = agents.into_iter().chain(tickets).position(|c| c == i) {
                    self.tiles.card = at;
                }
            }
        }
        self.pin_cursor();
        // A first click only points: one click opening a session is too easy when looking.
        if self.tiles.pointed == Some(hit) {
            self.zoom_in();
        } else {
            self.tiles.pointed = Some(hit);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Away;
    use crate::app::test_support::acme_app;

    #[test]
    fn cells_start_each_section_on_a_row_of_its_own() {
        assert_eq!(cells(&[2, 3], 2), [(0, 0), (0, 1), (1, 0), (1, 1), (2, 0)]);
        assert_eq!(cells(&[3, 1], 2), [(0, 0), (0, 1), (1, 0), (2, 0)]);
        assert_eq!(cells(&[0, 2], 3), [(0, 0), (0, 1)]);
        // No columns drawn yet is one.
        assert_eq!(cells(&[2], 0), [(0, 0), (1, 0)]);
    }

    #[test]
    fn arrows_move_through_the_grid_and_stop_at_its_edges() {
        let sections = [2, 5];
        // Agents: 0 1 / tickets: 2 3 4 / 5 6, three columns.
        let go = |at, code| moved(at, &sections, 3, code);
        assert_eq!(go(0, KeyCode::Right), 1);
        assert_eq!(go(1, KeyCode::Right), 2, "→ goes on to the next row");
        assert_eq!(go(6, KeyCode::Right), 6);
        assert_eq!(go(0, KeyCode::Left), 0);
        assert_eq!(go(1, KeyCode::Down), 3, "same column, the row below");
        assert_eq!(go(4, KeyCode::Down), 6, "the row's last where it's shorter");
        assert_eq!(go(4, KeyCode::Up), 1, "the agents' row has no third column");
        assert_eq!(go(5, KeyCode::Up), 2);
        assert_eq!(go(0, KeyCode::Up), 0);
        assert_eq!(go(6, KeyCode::Down), 6);
        assert_eq!(go(3, KeyCode::Char('k')), 1);
        assert_eq!(go(3, KeyCode::End), 6);
        assert_eq!(go(3, KeyCode::Home), 0);
        assert_eq!(go(3, KeyCode::Char('x')), 3);
    }

    #[test]
    fn moves_stay_in_the_grid_whatever_its_shape() {
        use proptest::prelude::*;
        let codes = [KeyCode::Left, KeyCode::Right, KeyCode::Up, KeyCode::Down];
        proptest!(ProptestConfig::with_cases(200), |(a in 0usize..6, t in 0usize..12,
            cols in 0usize..5, at in 0usize..18, k in 0usize..4)| {
            let n = a + t;
            prop_assume!(at < n);
            let to = moved(at, &[a, t], cols, codes[k]);
            prop_assert!(to < n);
        });
    }

    /// A tile counts each session as the footer and a folded header count it, in every state,
    /// away or not, asleep or not, and where its card shows ▲, ● or the spinner, the tile counts
    /// that: the views can't tell different stories.
    #[test]
    fn a_tally_is_what_the_footer_counts_and_the_badge_shows() {
        use crate::ui::badge_of;
        let mut app = acme_app();
        let aways = [
            None,
            Some(Away::Leaving(std::time::Instant::now())),
            Some(Away::HandedOff),
            Some(Away::Outside),
            Some(Away::Back),
        ];
        let states = [
            AgentState::Working,
            AgentState::Needs,
            AgentState::Done,
            AgentState::Idle,
            AgentState::NotStarted,
            AgentState::Exited,
        ];
        let tv = &mut app.tickets[0];
        let mut ended_unseen = 0;
        for away in aways {
            for state in states {
                for (asleep, seen) in [(false, false), (false, true), (true, false), (true, true)] {
                    (tv.away, tv.status.state, tv.asleep, tv.status.seen) =
                        (away, state, asleep, seen);
                    let case = format!("{away:?} {state:?} asleep {asleep} seen {seen}");
                    let t = tally(tv);
                    let wants = matches!(t, Some(Tally::Needs | Tally::Turn));
                    assert_eq!(wants, tv.needs_attention(), "{case}");
                    assert_eq!(t == Some(Tally::Needs), wants && state == AgentState::Needs);
                    assert_eq!(t == Some(Tally::Working), tv.working(), "{case}");
                    if let Some(b @ (Tally::Needs | Tally::Turn | Tally::Working)) = badge_of(tv) {
                        assert_eq!(t, Some(b), "{case}");
                    }
                    // A session that ended unseen shows `■ exited` and is counted, as the footer
                    // counts it.
                    if tv.away.is_none() && !asleep && state == AgentState::Exited && !seen {
                        assert_eq!((badge_of(tv), t), (Some(Tally::Turn), Some(Tally::Turn)));
                        ended_unseen += 1;
                    }
                    if t == Some(Tally::Asleep) {
                        assert_eq!(badge_of(tv), Some(Tally::Asleep), "{case}");
                    }
                }
            }
        }
        assert_eq!(ended_unseen, 1);
    }

    /// acme's tile and notes', from the same App the footer counts: together, what wants the
    /// user is what the footer counts with no session shown.
    #[test]
    fn a_projects_counts_are_what_the_footer_counts() {
        let mut app = acme_app();
        app.set_layout(Layout::Tiles);
        let all = (0..app.projects.len()).map(|p| app.members(p));
        let counts: Vec<_> = all.map(|m| Counts::of(m.iter().map(|&i| &app.tickets[i]))).collect();
        let (needs, done) = app.wanting();
        assert_eq!(counts.iter().map(|c| c.needs).sum::<usize>(), needs);
        assert_eq!(counts.iter().map(|c| c.turn).sum::<usize>(), done);
        // ENG-53 asks; acme-lead's turn and ENG-70's end weren't looked at; ENG-61 works.
        assert_eq!(counts[0], Counts { needs: 1, working: 1, turn: 2, asleep: 0 });
    }

    #[test]
    fn the_urgent_one_waited_longest_else_finished_else_works() {
        let mut app = acme_app();
        let at = |app: &App, key: &str| app.tickets.iter().position(|tv| tv.t.key == key).unwrap();
        let members = app.members(0);
        // ENG-53 is the one asking.
        assert_eq!(urgent(&app.tickets, &members), Some(at(&app, "ENG-53")));
        // Two asking: the older first.
        let (lead, eng53) = (at(&app, "acme-lead"), at(&app, "ENG-53"));
        app.tickets[lead].status.state = AgentState::Needs;
        app.tickets[lead].status.waiting_since = Some(100);
        app.tickets[eng53].status.waiting_since = Some(200);
        assert_eq!(urgent(&app.tickets, &members), Some(lead));
        // None asking: the finished turn not looked at (acme-lead's, done).
        app.tickets[lead].status.state = AgentState::Done;
        app.tickets[eng53].status.state = AgentState::Idle;
        assert_eq!(urgent(&app.tickets, &members), Some(lead));
        // Then an end not looked at, as the footer counts it: ENG-70's.
        app.tickets[lead].status.seen = true;
        let eng70 = at(&app, "ENG-70");
        assert_eq!(urgent(&app.tickets, &members), Some(eng70));
        // Then the one working.
        app.tickets[eng70].status.seen = true;
        assert_eq!(urgent(&app.tickets, &members), Some(at(&app, "ENG-61")));
        let eng61 = at(&app, "ENG-61");
        app.tickets[eng61].status.state = AgentState::Idle;
        assert_eq!(urgent(&app.tickets, &members), None);
    }
}
