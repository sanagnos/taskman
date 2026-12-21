//! What a person confirms in a browser before the service does it: the link, printed only when it's
//! on the service's own address and never opened here, the wait for the confirm, and what's said
//! when it doesn't come. Nothing here asks the service to act: each command sends its own request,
//! and takes only an answer of its own kind (`Asked::check`).

use super::api::{Operation, usable_id};
use super::auth::Session;
use super::login::{Pause, safe_link};
use super::{Failure, Service, exit, operation, status};
use crate::{untrusted, util};
use std::time::Instant;

/// An action that waits to be confirmed, in its command's words.
pub struct Asked {
    /// The operation's kind, which is also what the action is called: "delete".
    pub kind: &'static str,
    /// "deleting".
    pub doing: &'static str,
    /// "deleted".
    pub done: &'static str,
    /// What nothing does until it's confirmed: "is deleted".
    pub waits: &'static str,
    /// What holds once it's over without: "nothing was deleted".
    pub undone: &'static str,
    /// What `taskman remote status` shows of a box whose confirm wasn't seen.
    pub unseen: &'static str,
    /// The same of a box whose operation the service lost track of.
    pub untold: &'static str,
    /// What's said when the service sent no points with the link; "" for nothing.
    pub no_points: &'static str,
}

/// The most of the service's points that are shown, and of each.
const POINTS: usize = 8;
const POINT: usize = 300;

impl Asked {
    /// Refuses `op` unless it's this action on box `id`, before anything is said of it: the link
    /// would otherwise be printed, and the box said to be `done`, for something else.
    pub fn check(&self, op: &Operation, id: &str) -> Result<(), Failure> {
        if op.kind == self.kind && op.box_id == id && usable_id(&op.id) {
            return Ok(());
        }
        Err(Failure::from(format!(
            "the service answered about something other than {} your box {id}, so taskman stopped \
             there: `taskman remote status` shows your box as it is",
            self.doing
        )))
    }

    /// Prints how to confirm `op`, for box `id`, and waits until someone has or it ended without:
    /// the operation as it stands then. One that isn't waiting to be confirmed comes back as it is.
    pub fn confirmed(
        &self,
        session: &Session,
        op: Operation,
        id: &str,
        service: &Service,
        by: Instant,
        pause: Pause,
    ) -> Result<Operation, Failure> {
        if op.status != "unconfirmed" {
            return Ok(op);
        }
        eprintln!("{}", self.to_confirm(&op, id, service)?);
        let open = self.still_open(&op);
        // Past the request's own time, and no read since then got through, or it would have shown
        // how the request ended.
        operation::confirm(session, op, self.kind, &open, by, pause)?.map_err(|unfinished| {
            Failure::new(
                exit::TIMED_OUT,
                unfinished.said(&format!(
                    "taskman stopped waiting: the time to confirm the {} is over, and whether \
                     anyone did isn't known. `taskman remote status` shows {}",
                    self.kind, self.unseen
                )),
            )
        })
    }

    /// What to do to confirm `op`, for box `id`: the link, only when it's on the service's own
    /// address, and until when it works.
    pub fn to_confirm(
        &self,
        op: &Operation,
        id: &str,
        service: &Service,
    ) -> Result<String, Failure> {
        let Some(c) = op.confirmation.as_ref().filter(|c| safe_link(&c.link, service)) else {
            return Err(Failure::from(format!(
                "the service sent no link to confirm the {} with, or one that isn't on its own \
                 address: check remote_url; {}",
                self.kind,
                self.still_open(op)
            )));
        };
        let points = self.points(&c.points);
        Ok(format!(
            "To {} your box {id}, open this link in a browser, {}, and confirm there:\
             \n\n  {}\n\n{points}Nothing {} until you confirm. ctrl+c only stops waiting here: {}.",
            self.kind,
            service.opens(),
            untrusted::line(&c.link),
            self.waits,
            self.still_open(op)
        ))
    }

    /// The service's `points`, a line each, to go before what follows the link.
    fn points(&self, points: &[String]) -> String {
        let points: Vec<String> = points
            .iter()
            .map(|p| untrusted::line(p))
            .filter(|p| !p.trim().is_empty())
            .map(|p| format!("  - {}\n", util::truncate(&p, POINT)))
            .collect();
        if points.is_empty() {
            let none = self.no_points;
            return if none.is_empty() { String::new() } else { format!("{none}\n\n") };
        }
        let more = if points.len() > POINTS { "  - more, on the page itself\n" } else { "" };
        let shown: String = points.into_iter().take(POINTS).collect();
        format!("The service says:\n{shown}{more}\n")
    }

    /// How `op`, which nobody has confirmed, stands whatever becomes of the wait.
    fn still_open(&self, op: &Operation) -> String {
        let until = op.confirmation.as_ref().and_then(|c| c.expires_at.as_deref());
        let until = until.and_then(util::parse_ts).map(status::local_at).filter(|t| !t.is_empty());
        let until = until.map(|t| format!(" until {t}")).unwrap_or_default();
        format!(
            "the request stays open{until} and can still be confirmed; nothing {} before that",
            self.waits
        )
    }

    /// `f`, from asking for it: whether the service got that or not, it does nothing alone.
    pub fn only_asked(&self, f: &Failure) -> Failure {
        Failure::new(
            f.code,
            format!(
                "{}; a {} does nothing until it's confirmed in a browser",
                f.message.trim_end_matches('.'),
                self.kind
            ),
        )
    }

    /// The failure for `op`, which ended other than done, as far as the service knows.
    pub fn not_done(&self, op: &Operation) -> Failure {
        let Self { kind, done, undone, untold, .. } = self;
        let code = op.error.as_ref().map(|e| e.code.as_str());
        let (exit, unsaid) = match (op.status.as_str(), code) {
            ("cancelled", Some("declined")) => {
                (exit::DECLINED, format!("the {kind} was turned down, so {undone}"))
            }
            ("cancelled", Some("not_confirmed")) => {
                (exit::NOT_CONFIRMED, format!("nobody confirmed the {kind} in time, so {undone}"))
            }
            ("cancelled", _) => (exit::FAILED, format!("the {kind} was cancelled, so {undone}")),
            ("failed", Some("restored")) => {
                let said = detail(op).map(|d| format!("{}; ", d.trim_end_matches('.')));
                return Failure::from(format!(
                    "{}whether your box was {done} isn't known: `taskman remote status` shows \
                     {untold}",
                    said.unwrap_or_default()
                ));
            }
            _ => return operation::failure(op, kind),
        };
        Failure::new(exit, detail(op).unwrap_or(unsaid))
    }
}

/// What the service says of why `op` ended as it did, on one line.
fn detail(op: &Operation) -> Option<String> {
    let said = op.error.as_ref().map(|e| untrusted::line(&e.detail))?;
    (!said.trim().is_empty()).then_some(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_the_services_points_by_the_link() {
        let service = Service { url: "http://127.0.0.1:4010".into(), localhost: false };
        let asked = |no_points: &'static str| Asked {
            kind: "park",
            doing: "",
            done: "",
            waits: "changes",
            undone: "",
            unseen: "",
            untold: "",
            no_points,
        };
        let said = |points: serde_json::Value, no_points| {
            let op = serde_json::json!({"id": "op_a1", "status": "unconfirmed", "confirmation":
                {"link": "http://127.0.0.1:4010/page", "points": points}});
            let op = serde_json::from_value(op).unwrap();
            let said = asked(no_points).to_confirm(&op, "box_a1", &service).unwrap();
            let (_, after) = said.split_once("/page\n\n").unwrap();
            after.split_once("Nothing changes until you confirm.").unwrap().0.to_string()
        };
        let two = serde_json::json!(["Kept: this.", "Lost:\n\u{1b}[2Jthat.", " ", 7]);
        let shown = said(two, "");
        assert!(shown.starts_with("The service says:\n  - Kept: this.\n  - Lost: "), "{shown}");
        assert!(shown.ends_with("that.\n\n") && shown.lines().count() == 4, "{shown}");
        assert!(!shown.contains('\u{1b}'));
        let many = said(serde_json::json!(vec!["a".repeat(400); 9]), "");
        assert_eq!(many.lines().count(), 11);
        assert!(many.contains("…\n") && many.ends_with("  - more, on the page itself\n\n"));
        for none in [serde_json::json!(null), serde_json::json!([]), serde_json::json!("odd")] {
            assert_eq!(said(none.clone(), ""), "");
            assert_eq!(said(none, "It didn't say."), "It didn't say.\n\n");
        }
    }
}
