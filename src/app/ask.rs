//! What every dialog that opens by itself, or asks about text someone else wrote, goes by before
//! it takes an answer: keys typed for something else are kept from it (`Guard`), and a yes waits
//! until all of its text has been on screen (`Seen`). Also the line of requests waiting for their
//! dialogs (`App::ask_user`), which one session can't fill, and declining all of a session's.

use super::hold::KeyHold;
use super::{ASK_ARMS, AgentAsk, App, Asking, Mode, Scroll};
use crate::{add, untrusted, util};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How long after the last key of a line typed into a session a dialog that opens still takes
/// that line for unfinished.
const LINE: Duration = Duration::from_secs(30);
/// The most requests of one session that wait for the user at a time.
pub(super) const MAX_WAITING: usize = 5;
/// How long a session's requests are refused once the user has declined all of them.
const NO_MORE: Duration = Duration::from_secs(5 * 60);
/// With ctrl, declines all that a session asks for: no letter alone, which text would hold.
pub(super) const DECLINE_ALL: KeyCode = KeyCode::Char('x');

/// Keeps keys typed for a session, or for the form before it, from answering a dialog that just
/// opened. It takes no answer until the keyboard has been quiet for `ASK_ARMS`. That alone lets
/// through the Enter that ends a sentence after a pause, so text typed at the dialog, or into a
/// session just before it opened, makes the next Enter the end of that text and not an answer.
#[derive(Clone, Copy, Debug)]
pub struct Guard {
    hold: KeyHold,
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
        Guard { hold: KeyHold::from_now(ASK_ARMS), typed: typing, dropped: false }
    }

    /// Whether `key` may answer the dialog. One that scrolls `view` never does, and nor does text,
    /// but for the letter `yes` where the dialog takes one.
    pub fn lets(&mut self, key: &KeyEvent, view: &mut Scroll, yes: Option<char>) -> bool {
        self.hold.settle();
        let text = match key.code {
            KeyCode::Char(_) => !key.modifiers.contains(KeyModifiers::CONTROL),
            // With a modifier it starts another line of the same text.
            KeyCode::Enter => !key.modifiers.is_empty(),
            _ => false,
        };
        if self.hold.held() {
            // Scrolling answers nothing, so reading can start at once; letters are text until the
            // keyboard has been quiet.
            if !text && view.key(key.code) {
                return false;
            }
            self.hold.hold_key();
            self.dropped = true;
            self.typed = text || self.typed && key.code != KeyCode::Enter;
            return false;
        }
        if view.key(key.code) {
            return false;
        }
        if text {
            let answers = !self.typed && yes.is_some_and(|c| key.code == KeyCode::Char(c));
            self.typed |= !answers;
            return answers;
        }
        if key.code == KeyCode::Enter && self.typed {
            *self = Guard { dropped: true, ..Guard::new(false) };
            return false;
        }
        // A key held down since before the dialog opened.
        key.kind != KeyEventKind::Repeat
    }

    /// Text was pasted at the dialog: typed, as far as the next Enter goes.
    pub fn pasted(&mut self) {
        self.hold.hold_key();
        (self.typed, self.dropped) = (true, true);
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
}

impl Seen {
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
        self.total > 0 && self.rows >= self.total && !self.short
    }

    pub fn short(&self) -> bool {
        self.short
    }

    /// The first row not drawn yet.
    #[cfg(target_os = "linux")]
    pub fn next(&self) -> usize {
        self.rows
    }
}

/// Who asks: the name the request gives, and its project. A project to add names its own folder
/// there, and says the session's project in the name. None from the user's own shell.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Asker(String, Option<PathBuf>);

fn asker(req: &add::Request) -> Option<Asker> {
    let repo = req.project().is_none().then(|| req.repo.clone());
    Some(Asker(req.from.clone()?, repo))
}

fn by_same(a: &add::Request, b: &add::Request) -> bool {
    asker(a).is_some_and(|a| Some(a) == asker(b))
}

/// Whether they ask for the same, whenever each came.
fn same(a: &add::Request, b: &add::Request) -> bool {
    add::Request { reply_by: b.reply_by, ..a.clone() } == *b
}

/// The user's answer for all that a session asked for.
fn declined_all() -> String {
    let mins = NO_MORE.as_secs() / 60;
    format!(
        "the user declined everything this session asked for, and taskman takes no more requests \
         from it for {mins} minutes: tell them in your reply instead"
    )
}

/// The line after a key or a paste went to a session: when text was last typed, while no Enter has
/// ended it. An Enter with a modifier starts another line of the same text.
pub(super) fn line_after(line: Option<Instant>, key: &KeyEvent) -> Option<Instant> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter if key.modifiers.is_empty() => None,
        // Both empty the prompt.
        KeyCode::Char('c' | 'u') if ctrl => None,
        KeyCode::Char(_) if !ctrl => Some(Instant::now()),
        _ => line,
    }
}

impl App {
    /// Whether a line typed into a session is unfinished, so a dialog that opens now takes the
    /// Enter that ends it for that.
    pub(super) fn typing(&self) -> bool {
        self.line.is_some_and(|t| t.elapsed() < LINE)
    }

    /// The guard of the dialog open now, if it has one.
    pub(super) fn guard(&mut self) -> Option<&mut Guard> {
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
        if self.guard().is_some_and(|g| g.hold.settle()) {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// Puts a request in line for its dialog, or tells its command why not. The same one asked for
    /// again takes the place of the one that waits, so the user is asked once: the command that
    /// asked last is the one still waiting for the answer.
    pub(super) fn ask_user(&mut self, asking: Asking) {
        if let Err(why) = self.takes_ask(&asking.req) {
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
        self.asking.push_back(asking);
    }

    /// Whether another request of the session that made `req` may wait for the user.
    fn takes_ask(&mut self, req: &add::Request) -> Result<(), String> {
        self.refusing.retain(|(_, since)| since.elapsed() < NO_MORE);
        if asker(req).is_some_and(|a| self.refusing.iter().any(|(r, _)| *r == a)) {
            return Err(declined_all());
        }
        let open = match &self.mode {
            Mode::ConfirmAgent(ask) => Some(&ask.req),
            _ => None,
        };
        let again = self.asking.iter().map(|a| &a.req).chain(open).any(|r| same(r, req));
        if !again && self.waiting_with(req) >= MAX_WAITING {
            return Err(format!(
                "{MAX_WAITING} requests from this session already wait for the user, the most \
                 there can be: ask again once they've answered"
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
        self.asking.iter().map(|a| &a.req).chain(open).filter(|r| by_same(r, req)).count()
    }

    /// How many requests the dialog offers to decline at once: those that wait from its session.
    /// None when it's the only one, unless the user has just declined one from there: a session
    /// that asks again and again has one waiting at a time.
    pub fn declines_all(&self) -> Option<usize> {
        let Mode::ConfirmAgent(ask) = &self.mode else { return None };
        let n = self.waiting_with(&ask.req);
        let again = self.declined.is_some() && self.declined == asker(&ask.req);
        (n > 1 || n == 1 && again).then_some(n)
    }

    /// Notes whose request the user declined.
    pub(super) fn note_declined(&mut self, req: &add::Request) {
        self.declined = asker(req);
    }

    /// Declines what the dialog asks for with all else its session asked for, and what it asks for
    /// in the next minutes.
    pub(super) fn decline_all(&mut self, ask: AgentAsk) {
        let Some(who) = asker(&ask.req) else { return self.answer_ask(ask, false) };
        let waiting = std::mem::take(&mut self.asking);
        let (theirs, others): (Vec<_>, Vec<_>) =
            waiting.into_iter().partition(|a| by_same(&a.req, &ask.req));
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
            "Declined {what} from {}, and any more for {} minutes",
            untrusted::line(&who.0),
            NO_MORE.as_secs() / 60
        ));
        self.refusing.push((who, Instant::now()));
    }
}
