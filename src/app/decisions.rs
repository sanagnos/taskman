//! The TUI's side of `taskman posts add decision` and Codex's `add_post` tool: a session's decision
//! goes on the project's message board (`posts`) only once the user approves it in the dialog.
//! This is the one place that marks one approved, and it posts the text the dialog showed.

use super::sync::Msg;
use super::{App, Asking, Id, Mode};
use crate::store::Ticket;
use crate::{add, posts, untrusted, util};
use std::sync::atomic::Ordering;

/// What the command hears when taskman quits before the user answered.
pub(super) const QUIT: &str = "Not posted: taskman closed before the user answered. Tell them in \
                               your reply instead.";
const DECLINED: &str = "The user declined this decision. It wasn't posted.";

impl App {
    /// Queues a session's decision for its dialog, or refuses it. One taskman takes `late` is
    /// dropped: its session was told that it isn't posted.
    pub(super) fn decision_requested(&mut self, id: String, mut req: add::Request, late: bool) {
        if late {
            return;
        }
        match self.decision_asked(&req) {
            Ok((from, item)) => {
                (req.from, req.items) = (Some(from), vec![item]);
                self.asking.push_back(Asking { id, req, closed: false, folder: None });
            }
            Err(e) => add::reply(&id, &req, &[add::Line::err(e)]),
        }
    }

    /// Who asks and the decision, as the dialog shows them and an approval posts them. The command
    /// sends both that way, but anything can write to the inbox: the name goes by the session the
    /// post is kept under, and the text is put as the board keeps it.
    fn decision_asked(&self, req: &add::Request) -> Result<(String, add::Item), String> {
        self.takes_decisions(req)?;
        let (by, text) = req.decision().ok_or("a request holds one decision alone")?;
        let asks = self.tickets.iter().find(|tv| tv.t.is(&req.repo, by));
        let asks = asks.ok_or("this session's ticket is no longer in taskman")?;
        let item = add::Item::Decision { by: by.into(), text: posts::decision_text(text)? };
        Ok((add::from(by, Some(&asks.t)), item))
    }

    /// Whether the request's project is still there, with its message board on.
    pub(super) fn takes_decisions(&self, req: &add::Request) -> Result<(), String> {
        match self.projects.iter().find(|p| p.repo == req.repo) {
            Some(p) if p.message_board => Ok(()),
            Some(p) => Err(posts::off(p)),
            None => Err(format!(
                "the project in {} is no longer in taskman",
                untrusted::path(&req.repo)
            )),
        }
    }

    /// The user's answer to a decision. Approved, it's posted on a thread, as that waits for other
    /// writers, and the command is answered there, so a quit that waits for the thread
    /// (`end_asks`) leaves no command unanswered.
    pub(super) fn answer_decision(&mut self, id: String, req: add::Request, yes: bool) {
        if !yes {
            add::reply(&id, &req, &[add::Line::err(DECLINED)]);
            self.toast(format!("Declined a decision from {}", who(&req)));
            return;
        }
        // Asked again: the board can have been turned off, or the project deleted, meanwhile.
        if let Err(e) = self.takes_decisions(&req) {
            self.error(format!("Decision not posted: {e}"));
            add::reply(&id, &req, &[add::Line::err(e)]);
            return;
        }
        let (failed_req, now) = (req.clone(), util::now());
        self.on_board(
            format!("posting a decision from {}", who(&req)),
            move || {
                let (by, text) = req.decision().unwrap_or_default();
                let res = posts::Board::of(&req.repo).approve(by, text, now);
                let line = match &res {
                    Ok(n) => {
                        add::Line::ok(format!("The user approved it. Posted {n}, a decision."))
                    }
                    Err(e) => add::Line::err(format!("The user approved it, but {e}")),
                };
                add::reply(&id, &req, &[line]);
                Msg::Decided(req, res)
            },
            move |e| Msg::Decided(failed_req, Err(e)),
        );
    }

    /// Runs `work` on a message board on a thread, after what was started before it: a decision
    /// approved before its agent was renamed is posted before the agent's posts are moved, and
    /// two renames move them in order. A quit waits for it (`end_asks`).
    fn on_board(
        &mut self,
        what: String,
        work: impl FnOnce() -> Msg + Send + 'static,
        failed: impl FnOnce(String) -> Msg + Send + 'static,
    ) {
        let before = std::mem::take(&mut self.posting);
        let work = move || {
            before.into_iter().for_each(|t| drop(t.join()));
            work()
        };
        self.posting.push(self.reporter().spawn(what, work, failed));
    }

    /// Keeps what agent `old` posted its own under its new key: its posts and replies, and any
    /// decision still waiting for the user. Its new name is saved by now.
    pub(super) fn rename_posts(&mut self, old: &Id, t: &Ticket) {
        let from = add::from(&t.key, Some(t));
        let open = match &mut self.mode {
            Mode::ConfirmAgent(ask) => Some(&mut ask.req),
            _ => None,
        };
        for req in self.asking.iter_mut().map(|a| &mut a.req).chain(open) {
            if req.repo == old.0
                && let [add::Item::Decision { by, .. }] = &mut req.items[..]
                && *by == old.1
            {
                *by = t.key.clone();
                req.from = Some(from.clone());
            }
        }
        let ((repo, old), new, now) = (old.clone(), t.key.clone(), util::now());
        let from = untrusted::line(&from);
        let failed = format!("Couldn't move the posts of {from} to its new name");
        // With the board off nobody asked about posts that can't be read.
        let on = self.projects.iter().any(|p| p.repo == repo && p.message_board);
        let said = failed.clone();
        self.on_board(
            format!("moving the posts of {from}"),
            move || {
                let moved = posts::Board::of(&repo).rename(&old, &new, now, util::now());
                Msg::PostsMoved(match moved {
                    Ok(unread) if unread > 0 && on => Err(format!(
                        "Posts on the message board that can't be read: {unread} (taskman posts \
                         lists them). Any that {from} wrote stay under its old name"
                    )),
                    Ok(_) => Ok(()),
                    Err(e) => Err(format!("{failed}: {e}")),
                })
            },
            move |e| Msg::PostsMoved(Err(format!("{said}: {e}"))),
        );
    }

    /// Says what became of a decision the user approved.
    pub(super) fn decided(&mut self, req: &add::Request, res: Result<u64, String>) {
        match res {
            Ok(n) => self.toast(format!("Posted {n}, a decision from {}", who(req))),
            Err(e) => self.error(format!("Decision not posted: {}", super::inbox::toast_line(&e))),
        }
        self.dirty.store(true, Ordering::Relaxed);
    }
}

/// Who asks, for a toast.
fn who(req: &add::Request) -> String {
    untrusted::line(req.from.as_deref().unwrap_or("a session"))
}
