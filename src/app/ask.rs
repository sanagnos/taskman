//! What every dialog that opens by itself, or asks about text someone else wrote, goes by before
//! it takes an answer: keys typed for something else are kept from it (`Guard`), and a yes waits
//! until all of its text has been on screen (`Seen`). Also the line of requests waiting for their
//! dialogs (`App::ask_user`), which one session can't fill, and declining all of a session's.

use super::hold::KeyHold;
use super::{ASK_ARMS, AgentAsk, App, Asking, Mode, Scroll};
use crate::store::Ticket;
use crate::{add, untrusted, util};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How long after the last key of a line typed into a session a dialog that opens still takes
/// that line for unfinished.
const LINE: Duration = Duration::from_secs(30);
/// The wait of a dialog in a run (`App::in_a_run`), in place of `ASK_ARMS`. No terminal tells
/// taskman a key's repeat from a press, so this is what keeps an Enter held down on one dialog from
/// answering the next: it must outlast the wait before a key's first repeat, 0.5 s to 0.66 s unless
/// the user made it longer. On a keyboard set to over 1.1 s it doesn't, nor `ASK_ARMS` over 1.5 s.
pub(super) const RUN_ARMS: Duration = Duration::from_millis(1100);
/// How long after an answer the next dialog still opens straight after it: it takes one pass of the
/// loop, unless something held it up, and then it opens by itself.
const RUN: Duration = Duration::from_secs(1);
/// How many letters make a line: fewer answer a CLI's own menu or prompt, which takes no Enter.
const LETTERS: usize = 3;
/// The most requests of one session that wait for the user at a time.
pub(super) const MAX_WAITING: usize = 10;
/// How long a session's requests are refused once the user has declined all of them.
const NO_MORE: Duration = Duration::from_secs(5 * 60);
/// With ctrl, declines all that a session asks for: no letter alone, which text would hold.
pub(super) const DECLINE_ALL: KeyCode = KeyCode::Char('x');

/// Keeps keys typed for a session, or for the form before it, from answering a dialog that just
/// opened. It takes no answer until the keyboard has been quiet for `ASK_ARMS`: every key starts
/// that wait again, whatever it's for, except one that scrolls a dialog the keyboard has been
/// quiet at before. That alone lets through the Enter that ends a sentence after a pause, so text
/// typed at the dialog, or into a session just before it opened, makes the next Enter the end of
/// that text and not an answer. In a run of dialogs the wait is `RUN_ARMS`, until a key comes that
/// answers and scrolls nothing here.
#[derive(Clone, Copy, Debug)]
pub struct Guard {
    hold: KeyHold,
    /// How long the keyboard must be quiet: `ASK_ARMS`, or `RUN_ARMS`.
    wait: Duration,
    /// The keyboard has been quiet once since it opened: what scrolls it now is meant for it.
    met: bool,
    /// Text was typed, and no Enter since.
    typed: bool,
    /// A key was dropped, so the dialog says what it waits for.
    dropped: bool,
}

/// Why Enter wouldn't answer a dialog now, for its hint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Waits {
    /// Text was typed: the next Enter ends it.
    Line,
    /// The keyboard hasn't been quiet long enough.
    Quiet,
}

impl Guard {
    /// For a dialog that opens now; `typing`: a line typed elsewhere is unfinished.
    pub fn new(typing: bool) -> Guard {
        Guard::waiting(ASK_ARMS, typing)
    }

    /// For a dialog that opens straight after the user answered another.
    pub(super) fn in_a_run(typing: bool) -> Guard {
        Guard::waiting(if typing { ASK_ARMS } else { RUN_ARMS }, typing)
    }

    fn waiting(wait: Duration, typed: bool) -> Guard {
        Guard { hold: KeyHold::from_now(wait), wait, met: false, typed, dropped: false }
    }

    /// Whether `key` may answer the dialog: one that then doesn't is `missed`. One that scrolls
    /// `view` never does, and nor does text, but for the letter `yes` where the dialog takes one.
    pub fn lets(&mut self, key: &KeyEvent, view: &mut Scroll, yes: Option<char>) -> bool {
        self.settle();
        // Shift alone, as some terminals report it.
        if matches!(key.code, KeyCode::Modifier(_)) {
            return false;
        }
        let text = match key.code {
            KeyCode::Char(_) => !key.modifiers.contains(KeyModifiers::CONTROL),
            // With a modifier it starts another line of the same text.
            KeyCode::Enter => !key.modifiers.is_empty(),
            _ => false,
        };
        let was = view.top;
        // Reading can start at once. Letters are text, though `view` takes some.
        if !text && view.key(key.code) {
            if !self.met || view.top == was {
                self.missed();
            }
            return false;
        }
        // Meant for something else, so the user isn't just answering one dialog after another.
        if text || !matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
            self.wait = ASK_ARMS;
        }
        if text
            && !self.typed
            && !self.hold.held()
            && yes.is_some_and(|c| key.code == KeyCode::Char(c))
        {
            return true;
        }
        let ends = key.code == KeyCode::Enter && self.typed && !text;
        // Or a key held down since before the dialog opened.
        if text || ends || self.hold.held() || key.kind == KeyEventKind::Repeat {
            self.typed = text || self.typed && !ends;
            self.missed();
            return false;
        }
        true
    }

    /// A key came that did nothing here: the wait starts again.
    pub fn missed(&mut self) {
        self.hold = KeyHold::from_now(self.wait);
        self.dropped = true;
    }

    /// Whether the wait ends now.
    fn settle(&mut self) -> bool {
        let over = self.hold.settle();
        self.met |= over;
        over
    }

    /// Text was pasted at the dialog: typed, as far as the next Enter goes.
    pub fn pasted(&mut self) {
        self.wait = ASK_ARMS;
        self.missed();
        self.typed = true;
    }

    pub fn waits(&self) -> Option<Waits> {
        match self {
            _ if self.typed => Some(Waits::Line),
            _ if self.dropped && self.hold.held() => Some(Waits::Quiet),
            _ => None,
        }
    }

    /// For tests: as if it had been quiet for most of the wait.
    #[cfg(test)]
    pub fn nearly_quiet(&mut self) {
        self.hold.end_at(Instant::now() + ASK_ARMS / 2);
    }

    /// For tests: as if the keyboard had been quiet long enough.
    #[cfg(test)]
    pub fn quiet(&mut self) {
        self.hold.end_at(Instant::now());
    }
}

/// How much of a dialog's body has been drawn, whatever the keys scrolled past meanwhile: several
/// can come between two frames, and End skips what's between.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seen {
    /// The rows drawn so far, from the first with none left out, of `total`, at this width.
    rows: usize,
    total: usize,
    width: u16,
    /// The last frame had no room to show a row between its edge rows.
    short: bool,
    /// A row, at this width, held something a terminal didn't draw.
    hidden: bool,
}

impl Seen {
    /// The last frame didn't draw all of a row's text (`dialogs::drawn_whole`).
    pub fn hid(&mut self) {
        self.hidden = true;
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// A frame `width` wide drew rows `drawn` of `total`, in a view `height` rows tall.
    pub fn drew(&mut self, width: u16, drawn: std::ops::Range<usize>, total: usize, height: usize) {
        // Wrapped otherwise, its rows are others.
        if (self.width, self.total) != (width, total) {
            *self = Seen { width, total, ..Seen::default() };
        }
        self.short = width == 0 || height < 3 && height < total;
        if !self.short && drawn.start <= self.rows {
            self.rows = self.rows.max(drawn.end);
        }
    }

    /// Whether every row has been drawn, and the screen still has room for some; false before the
    /// first frame.
    pub fn all(&self) -> bool {
        self.total > 0 && self.rows >= self.total && !self.short && !self.hidden
    }

    pub fn short(&self) -> bool {
        self.short
    }

    /// Scrolls `view` to the first row not drawn yet, under the edge row; false when the screen is
    /// too short to show any.
    pub fn show_next(&self, view: &mut Scroll) -> bool {
        view.top = self.rows.saturating_sub(1).min(view.max);
        !self.short
    }
}

/// Who asks: the name the request gives, and its project. None there for one asking for a project
/// that isn't a session in taskman, as its request names only the new folder.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Asker(String, Option<PathBuf>);

/// Whether they ask for the same, whenever each came.
fn same(a: &add::Request, b: &add::Request) -> bool {
    add::Request { reply_by: b.reply_by, ..a.clone() } == *b
}

/// What a request asks the user for, for its notification: taskman's words only.
fn wants(req: &add::Request) -> &'static str {
    if req.project().is_some() {
        "a project to approve"
    } else if req.decision().is_some() {
        "a decision to approve"
    } else {
        match req.new_tickets().len() {
            0 => "an agent to approve",
            1 => "a new ticket to approve",
            _ => "new tickets to approve",
        }
    }
}

/// The user's answer for all that a session asked for.
fn declined_all() -> String {
    let mins = NO_MORE.as_secs() / 60;
    format!(
        "the user declined everything this session asked for, and taskman takes no more requests \
         from it for {mins} minutes, or until they write to you: tell them in your reply instead"
    )
}

/// The line being typed into a session, as far as its keys tell.
#[derive(Clone, Copy, Debug)]
pub(super) struct Line {
    /// When text was last typed.
    at: Instant,
    letters: usize,
    /// The last key was Esc.
    esc: bool,
}

impl Line {
    /// The line after `key` went to a session: none once it's sent or emptied. An Enter with a
    /// modifier starts another line of the same text, and deleting a word may leave others.
    pub(super) fn after(line: Option<Line>, key: &KeyEvent) -> Option<Line> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter if key.modifiers.is_empty() => None,
            // Twice clears a prompt; once leaves it, as in the CLIs' vim mode.
            KeyCode::Esc => line.filter(|l| !l.esc).map(|l| Line { esc: true, ..l }),
            KeyCode::Char('c' | 'u') if ctrl => None,
            KeyCode::Backspace if key.modifiers.is_empty() => line
                .map(|l| Line { letters: l.letters - 1, esc: false, ..l })
                .filter(|l| l.letters > 0),
            KeyCode::Char(_) if !ctrl => Some(Line::of(line, 1)),
            _ => line.map(|l| Line { esc: false, ..l }),
        }
    }

    /// The line after `text` was pasted: for someone's to send, however short.
    pub(super) fn pasted(line: Option<Line>, text: &str) -> Option<Line> {
        if text.is_empty() { line } else { Some(Line::of(line, text.chars().count().max(LETTERS))) }
    }

    fn of(line: Option<Line>, more: usize) -> Line {
        Line { at: Instant::now(), letters: line.map_or(0, |l| l.letters) + more, esc: false }
    }

    /// For tests: a line of a few words last typed at `at`.
    #[cfg(test)]
    pub(super) fn typed_at(at: Instant) -> Line {
        Line { at, letters: 20, esc: false }
    }
}

impl App {
    /// Whether a line typed into a session is unfinished, so a dialog that opens now takes the
    /// Enter that ends it for that.
    pub(super) fn typing(&self) -> bool {
        self.line.is_some_and(|l| l.letters >= LETTERS && l.at.elapsed() < LINE)
    }

    /// Notes that the user answered a dialog, for the next one if it's waiting already. One that
    /// comes later opens by itself, however soon: nothing told the user to expect it.
    pub(super) fn answered_ask(&mut self) {
        self.answered = (!self.asking.is_empty()).then(Instant::now);
    }

    /// Whether a dialog that opens now does so straight after the user answered another, with no
    /// key or paste since (`on_key` and `on_paste` clear it).
    pub(super) fn in_a_run(&mut self) -> bool {
        self.answered.take().is_some_and(|at| at.elapsed() < RUN)
    }

    /// The guard of the dialog open now, if it has one.
    pub(crate) fn guard(&mut self) -> Option<&mut Guard> {
        match &mut self.mode {
            Mode::ConfirmAgent(ask) => Some(&mut ask.guard),
            #[cfg(target_os = "linux")]
            Mode::OfferConfig(offer) => Some(&mut offer.guard),
            _ => None,
        }
    }

    /// How long until the dialog open now takes an answer, for the event loop's wait (`tick_in`):
    /// its hint says so then.
    pub(super) fn guard_ends_in(&self) -> Option<Duration> {
        match &self.mode {
            Mode::ConfirmAgent(ask) => ask.guard.hold.ends_in(),
            #[cfg(target_os = "linux")]
            Mode::OfferConfig(offer) => offer.guard.hold.ends_in(),
            _ => None,
        }
    }

    pub(super) fn follow_guard(&mut self) {
        if self.guard().is_some_and(|g| g.settle()) {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// The session that made `req`, None from the user's own shell. A request for a project names
    /// its folder in place of the session's project, whose name comes after the session's
    /// (`project::asker`), so it's found by the two.
    pub(super) fn asker(&self, req: &add::Request) -> Option<Asker> {
        let from = req.from.clone()?;
        if req.project().is_none() {
            return Some(Asker(from, Some(req.repo.clone())));
        }
        let session = self.tickets.iter().map(|tv| &tv.t).find_map(|t| {
            let p = self.projects.iter().find(|p| p.repo == t.repo)?;
            let name = add::from(&t.key, Some(t));
            (from == format!("{name} ({})", untrusted::line(&p.name)))
                .then(|| Asker(name, Some(t.repo.clone())))
        });
        Some(session.unwrap_or(Asker(from, None)))
    }

    fn by_same(&self, a: &add::Request, b: &add::Request) -> bool {
        self.asker(a).is_some_and(|a| Some(a) == self.asker(b))
    }

    /// Agent `old` is `new` from now: what it asked for goes by its new name, as do the limit on
    /// it and an answer to all of it.
    pub(super) fn rename_asker(&mut self, old: &Ticket, new: &Ticket) {
        let (was, is) = (add::from(&old.key, Some(old)), add::from(&new.key, Some(new)));
        let project = self.projects.iter().find(|p| p.repo == old.repo);
        let of_project = project.map(|p| format!(" ({})", untrusted::line(&p.name)));
        let open = match &mut self.mode {
            Mode::ConfirmAgent(ask) => Some(&mut ask.req),
            _ => None,
        };
        let asking = self.asking.iter_mut().map(|a| &mut a.req).chain(open);
        for req in asking.chain(self.looks.requests()) {
            // As `asker` reads them.
            let after = if req.project().is_some() { of_project.as_deref() } else { Some("") };
            if (req.project().is_some() || req.repo == old.repo)
                && after.is_some_and(|after| req.from == Some(format!("{was}{after}")))
            {
                req.from = Some(format!("{is}{}", after.unwrap_or_default()));
            }
        }
        let was = Asker(was, Some(old.repo.clone()));
        for who in self.refusing.iter_mut().map(|(who, _)| who).chain(&mut self.declined) {
            if *who == was {
                who.0.clone_from(&is);
            }
        }
    }

    /// The project called `old` is `new` from now: requests for projects name their
    /// session's after it.
    pub(super) fn rename_asking_project(&mut self, old: &str, new: &str) {
        let [old, new] = [old, new].map(|name| format!(" ({})", untrusted::line(name)));
        let open = match &mut self.mode {
            Mode::ConfirmAgent(ask) => Some(&mut ask.req),
            _ => None,
        };
        let asking = self.asking.iter_mut().map(|a| &mut a.req).chain(open);
        for req in asking.chain(self.looks.requests()).filter(|r| r.project().is_some()) {
            if let Some(session) = req.from.as_deref().and_then(|f| f.strip_suffix(&old)) {
                req.from = Some(format!("{session}{new}"));
            }
        }
    }

    /// Text was typed or pasted into session `i`.
    pub(super) fn typed_into(&mut self, i: usize) {
        let t = &self.tickets[i].t;
        self.typed_in.insert((t.repo.clone(), t.key.clone()));
    }

    /// An Enter went to session `i`. One that sends what was typed there, and not one that answers
    /// a menu, is the user writing to it: what it asks for is put to them again.
    pub(super) fn entered(&mut self, i: usize) {
        let t = &self.tickets[i].t;
        if self.typed_in.remove(&(t.repo.clone(), t.key.clone())) {
            let to = Asker(add::from(&t.key, Some(t)), Some(t.repo.clone()));
            self.refusing.retain(|(who, _)| *who != to);
        }
    }

    /// The input read next was held back in the terminal: what's in it was typed before now,
    /// perhaps before the dialog opened.
    pub fn input_was_held(&mut self) {
        if let Some(guard) = self.guard() {
            guard.missed();
        }
    }

    /// Puts a request in line for its dialog, or tells its command why not. The same one asked for
    /// again takes the place of the one that waits, so the user is asked once: the command that
    /// asked last is the one still waiting for the answer.
    pub(super) fn ask_user(&mut self, mut asking: Asking) {
        asking.req = asking.req.into_shown();
        if let Err(why) = self.takes_ask(&asking.req, asking.closed) {
            self.ask_refused(&asking.id, &asking.req, why);
            return;
        }
        // An agent's command doesn't wait for the user.
        let answered = |req: &add::Request| req.agent().is_some() && req.project().is_none();
        if answered(&asking.req) {
            let asked = add::asked(&asking.req, self.agent_open(&asking.req));
            add::reply(&asking.id, &asking.req, &asked);
        }
        let open = match &mut self.mode {
            Mode::ConfirmAgent(ask) => Some((&mut ask.id, &mut ask.req)),
            _ => None,
        };
        let mut waiting = self.asking.iter_mut().map(|a| (&mut a.id, &mut a.req)).chain(open);
        if let Some((id, req)) = waiting.find(|(_, req)| same(req, &asking.req)) {
            if !answered(req) {
                let said = "Asked for again since: the newer command gets the user's answer.";
                add::reply(id, req, &[add::Line::ok(said)]);
            }
            (*id, *req) = (asking.id, asking.req);
            return;
        }
        // Not for one left while taskman was closed: no command waits for its answer, and several
        // could come at once.
        if !asking.closed {
            let from = asking.req.from.as_deref().unwrap_or("taskman add");
            let text = crate::notify::text(from.trim_start_matches("✦ "), wants(&asking.req));
            // No session's screen shows it, whichever is selected.
            self.call_user(text, false);
        }
        self.asking.push_back(asking);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// How many requests wait for their dialogs, which open only once nothing else has the keys:
    /// in the needs-you view, once it closes.
    pub fn requests_waiting(&self) -> usize {
        self.asking.len()
    }

    /// Whether another request of the session that made `req` may wait for the user. One queued
    /// while taskman was `closed` may, however many wait: its command was told they'd be asked.
    fn takes_ask(&mut self, req: &add::Request, closed: bool) -> Result<(), String> {
        add::check_shown(req)?;
        self.refusing.retain(|(_, since)| since.elapsed() < NO_MORE);
        if self.asker(req).is_some_and(|a| self.refusing.iter().any(|(r, _)| *r == a)) {
            return Err(declined_all());
        }
        let open = match &self.mode {
            Mode::ConfirmAgent(ask) => Some(&ask.req),
            _ => None,
        };
        let again = self.asking.iter().map(|a| &a.req).chain(open).any(|r| same(r, req));
        if !again && !closed && self.waiting_with(req) >= MAX_WAITING {
            // The commands that add an agent don't hear what became of it.
            let heard = match req.agent() {
                Some(_) => " (`taskman status` lists the agents they've approved)",
                None => "",
            };
            return Err(format!(
                "{MAX_WAITING} requests from this session already wait for the user, the most \
                 there can be: ask again once they've answered{heard}"
            ));
        }
        Ok(())
    }

    /// Says a request isn't put to the user, `why`: to its command, or to them when it was queued
    /// while taskman was closed and has nobody waiting.
    fn ask_refused(&mut self, id: &str, req: &add::Request, why: String) {
        if req.project().is_some() {
            self.project_refused(id, req, why);
            return;
        }
        if add::queued(req, util::now()) {
            let from = untrusted::line(req.from.as_deref().unwrap_or("a session"));
            self.error(format!("Dropped a request from {from}: {why}"));
        }
        add::reply(id, req, &[add::Line::err(why)]);
    }

    /// How many requests wait for the user from the session that made `req`, the one in the dialog
    /// included.
    fn waiting_with(&self, req: &add::Request) -> usize {
        let open = match &self.mode {
            Mode::ConfirmAgent(ask) => Some(&ask.req),
            _ => None,
        };
        self.asking.iter().map(|a| &a.req).chain(open).filter(|r| self.by_same(r, req)).count()
    }

    /// How many requests the dialog offers to decline at once: those that wait from its session.
    /// None when it's the only one, unless the user has just declined one from there: a session
    /// that asks again and again has one waiting at a time. Nor while a line is unfinished: in one,
    /// ctrl+x is a shell's or an editor's.
    pub fn declines_all(&self) -> Option<usize> {
        let Mode::ConfirmAgent(ask) = &self.mode else { return None };
        if ask.guard.typed {
            return None;
        }
        let n = self.waiting_with(&ask.req);
        let again = self.declined.is_some() && self.declined == self.asker(&ask.req);
        (n > 1 || n == 1 && again).then_some(n)
    }

    /// Notes whose request the user declined.
    pub(super) fn note_declined(&mut self, req: &add::Request) {
        self.declined = self.asker(req);
    }

    /// Declines what the dialog asks for with all else its session asked for, and what it asks for
    /// in the next minutes.
    pub(super) fn decline_all(&mut self, ask: AgentAsk) {
        let Some(who) = self.asker(&ask.req) else { return self.answer_ask(ask, false) };
        let waiting = std::mem::take(&mut self.asking);
        let (theirs, others): (Vec<_>, Vec<_>) =
            waiting.into_iter().partition(|a| self.by_same(&a.req, &ask.req));
        self.asking = others.into();
        let n = theirs.len() + 1;
        for (id, req) in theirs.into_iter().map(|a| (a.id, a.req)).chain([(ask.id, ask.req)]) {
            // An agent's request was answered as it came.
            if req.agent().is_none() || req.project().is_some() {
                add::reply(&id, &req, &[add::Line::err(declined_all())]);
            }
        }
        let what = if n == 1 { "the request".into() } else { format!("all {n} requests") };
        self.toast(format!(
            "Declined {what} from {}, and any more for {} minutes or until you write to it",
            untrusted::line(&who.0),
            NO_MORE.as_secs() / 60
        ));
        self.refusing.push((who, Instant::now()));
    }
}
