//! `taskman remote delete`: asks the service to delete the box, prints the link a person confirms
//! it at in a browser, and waits for that, then until the box is gone. Nothing is deleted without
//! the confirm, which no terminal can give: taskman never opens the link itself.

use super::api::Operation;
use super::attach::the_box;
use super::client::{Client, Request};
use super::login::{Pause, safe_link};
use super::status::{self, session};
use super::{Failure, Service, exit, operation, ssh};
use crate::{untrusted, util};
use std::path::Path;
use std::time::{Duration, Instant};

/// How long `delete` waits: for the confirm, then, from when it sees that, for the box to go.
#[derive(Clone, Copy)]
pub struct Limits {
    pub confirm: Duration,
    pub delete: Duration,
}

/// Each past the time the service itself gives it, so its end is seen.
pub const LIMITS: Limits =
    Limits { confirm: Duration::from_secs(12 * 60), delete: Duration::from_secs(15 * 60) };

pub fn delete(
    client: &Client,
    service: &Service,
    dir: &Path,
    limits: Limits,
    pause: Pause,
) -> Result<i32, Failure> {
    let session = session(client, dir)?;
    // Every call up to the confirm counts against its limit.
    let by = Instant::now() + limits.confirm;
    let Some(b) = the_box(&session, Some(by))? else {
        // Left by a delete whose wait was cut off, or made from another PC.
        forget_box(dir);
        return Err(Failure::new(
            exit::BOX_STOPPED,
            "you have no box, so there's nothing to delete",
        ));
    };
    // Sent twice it does no harm: the service answers with the request already open.
    let path = format!("/v1/boxes/{}", b.id);
    let request = Request { by: Some(by), ..Request::repeatable("DELETE", &path) };
    // One under way already was confirmed.
    let under_way = b.state == "deleting";
    let answer = session.call(&request).map_err(|f| if under_way { f } else { only_asked(&f) })?;
    // A service that doesn't offer the call knows the box's address, but not for a delete.
    if answer.status == 405 {
        return Err("this service doesn't offer deleting a box, so nothing was deleted".into());
    }
    // Gone since the list, as when a first answer was lost: the list has to agree.
    if answer.status == 404 && the_box(&session, Some(by))?.is_none() {
        eprintln!("Your box {} is gone already, so there's nothing left to delete.", b.id);
        forget_box(dir);
        return Ok(0);
    }
    let op: Operation = answer.read()?;
    check(&op, &b.id)?;
    let op = if op.status == "unconfirmed" {
        eprintln!("{}", to_confirm(&op, &b.id, service)?);
        let open = still_open(&op);
        match operation::confirm(&session, op, &open, by, &mut *pause)? {
            Ok(op) => op,
            // Past the request's own time, and no read since then got through, or it would have
            // shown how the request ended.
            Err(unfinished) => {
                return Err(Failure::new(
                    exit::TIMED_OUT,
                    unfinished.said(
                        "taskman stopped waiting: the time to confirm the delete is over, and \
                         whether anyone did isn't known. `taskman remote status` shows whether \
                         you still have the box",
                    ),
                ));
            }
        }
    } else {
        op
    };
    if !op.ended() {
        eprintln!("{}:", operation::waiting("Deleting your box", "delete"));
    }
    // Ended already or not: the wait says the steps.
    let by = Instant::now() + limits.delete;
    let op = match operation::wait(&session, op, "delete", by, pause)? {
        Ok(op) => op,
        Err(unfinished) => {
            return Err(Failure::new(
                exit::TIMED_OUT,
                unfinished.said(
                    "your box is still being deleted, and that carries on without taskman: \
                     `taskman remote status` says when it's gone",
                ),
            ));
        }
    };
    if op.status != "done" {
        return Err(not_deleted(&op));
    }
    forget_box(dir);
    eprintln!(
        "Your box {} is deleted. This PC stays logged in; `taskman remote up` would create a new \
         box.",
        b.id
    );
    Ok(0)
}

/// Refuses `op` unless it's a delete of box `id`, before anything is said of it: the link would
/// otherwise be printed, and the box said to be deleted, for something else.
fn check(op: &Operation, id: &str) -> Result<(), Failure> {
    if op.kind == "delete" && op.box_id == id && super::api::usable_id(&op.id) {
        return Ok(());
    }
    Err(Failure::from(format!(
        "the service answered about something other than deleting your box {id}, so taskman \
         stopped there: `taskman remote status` shows your box as it is"
    )))
}

/// What to do to confirm `op`, the delete of box `id`: the link, only when it's on the service's
/// own address, and until when it works.
fn to_confirm(op: &Operation, id: &str, service: &Service) -> Result<String, Failure> {
    let Some(c) = op.confirmation.as_ref().filter(|c| safe_link(&c.link, service)) else {
        return Err(Failure::from(format!(
            "the service sent no link to confirm the delete with, or one that isn't on its own \
             address: check remote_url; {}",
            still_open(op)
        )));
    };
    Ok(format!(
        "To delete your box {id}, open this link in a browser, {}, and confirm there:\
         \n\n  {}\n\nNothing is deleted until you confirm. ctrl+c only stops waiting here: {}.",
        service.opens(),
        untrusted::line(&c.link),
        still_open(op)
    ))
}

/// How `op`, a delete nobody has confirmed, stands whatever becomes of the wait.
fn still_open(op: &Operation) -> String {
    let until = op.confirmation.as_ref().and_then(|c| c.expires_at.as_deref());
    let until = until.and_then(util::parse_ts).map(status::local_at).filter(|t| !t.is_empty());
    let until = until.map(|t| format!(" until {t}")).unwrap_or_default();
    format!(
        "the request stays open{until} and can still be confirmed; nothing is deleted before that"
    )
}

/// `f`, from asking for the delete: whether the service got that or not, it does nothing alone.
fn only_asked(f: &Failure) -> Failure {
    Failure::new(
        f.code,
        format!(
            "{}; a delete does nothing until it's confirmed in a browser",
            f.message.trim_end_matches('.')
        ),
    )
}

/// The failure for a delete that ended with the box not deleted, as far as the service knows.
fn not_deleted(op: &Operation) -> Failure {
    let code = op.error.as_ref().map(|e| e.code.as_str());
    let (exit, unsaid) = match (op.status.as_str(), code) {
        ("cancelled", Some("declined")) => {
            (exit::DECLINED, "the delete was turned down, so nothing was deleted")
        }
        ("cancelled", Some("not_confirmed")) => {
            (exit::NOT_CONFIRMED, "nobody confirmed the delete in time, so nothing was deleted")
        }
        ("cancelled", _) => (exit::FAILED, "the delete was cancelled, so nothing was deleted"),
        ("failed", Some("restored")) => {
            let said = detail(op).map(|d| format!("{}; ", d.trim_end_matches('.')));
            return Failure::from(format!(
                "{}whether your box was deleted isn't known: `taskman remote status` shows \
                 whether you still have it",
                said.unwrap_or_default()
            ));
        }
        _ => return operation::failure(op, "delete"),
    };
    Failure::new(exit, detail(op).unwrap_or_else(|| unsaid.into()))
}

/// What the service says of why `op` ended as it did, on one line.
fn detail(op: &Operation) -> Option<String> {
    let said = op.error.as_ref().map(|e| untrusted::line(&e.detail))?;
    (!said.trim().is_empty()).then_some(said)
}

/// Deletes what attaching kept for a box that's gone; the login and the key stay. The box is gone
/// whatever comes of it, so a failure is only said.
fn forget_box(dir: &Path) {
    if let Err(f) = ssh::forget_box(dir) {
        eprintln!("taskman remote: {}", untrusted::clean(&f.message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::{Kept, Login};
    use crate::replay::{self, Answer, DROP, HANG};
    use crate::store;
    use serde_json::{Value, json};
    use std::path::PathBuf;

    /// A logged-in folder with what an attach left in it.
    fn logged_in(name: &str) -> PathBuf {
        let dir = store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        ssh::stub_keygen();
        ssh::public_key(&dir).unwrap();
        let tokens = json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_r"});
        Login::new(&dir, Kept::File)
            .at(crate::remote::client::TEST_SERVICE)
            .save(&serde_json::from_value(tokens).unwrap())
            .unwrap();
        for f in OF_THE_BOX {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        dir
    }

    const OF_THE_BOX: [&str; 3] = ["id_ed25519-cert.pub", "known_hosts", "ssh_config"];

    /// Whether what attaching kept for the box is there: all of it or none. The login and the key
    /// always are.
    fn box_kept(dir: &Path) -> bool {
        assert!(ssh::has_key(dir) && Login::read(dir).unwrap().is_some());
        let there = OF_THE_BOX.iter().filter(|f| dir.join(f).exists()).count();
        assert!(there == 0 || there == OF_THE_BOX.len(), "{there} of the box's files are left");
        there > 0
    }

    fn boxes(state: &str) -> Answer {
        Answer::new(200, json!({"boxes": [{"id": "box_a1", "state": state}]}).to_string())
    }

    fn no_box() -> Answer {
        Answer::new(200, r#"{"boxes": []}"#)
    }

    fn not_found() -> Answer {
        Answer::new(404, r#"{"code": "not_found", "detail": "No such box."}"#)
    }

    /// The delete as it stands: `confirm` is its first step's status, `stop` the next one's.
    fn op(status: u16, state: &str, confirm: &str, stop: &str, error: &Value) -> Answer {
        let at = |s: &str| (s != "queued").then_some("2026-12-06T09:30:00Z");
        let step = |name: &str, summary: &str, s: &str| {
            json!({"name": name, "summary": summary, "status": s, "started_at": at(s),
                "ended_at": null})
        };
        let body = json!({"id": "op_a1", "kind": "delete", "box_id": "box_a1", "status": state,
            "created_at": "2026-12-06T09:30:00Z", "ended_at": null,
            "steps": [step("confirm", "Waiting for you", confirm),
                step("step_a", "Doing step A", stop)],
            "error": error, "confirmation": null});
        Answer::new(status, body.to_string())
    }

    /// `op` for a request nobody has confirmed, with the link on the address it's asked at.
    fn unconfirmed(status: u16, link: &str) -> Answer {
        Answer::new(status, to_be_confirmed(link).to_string())
    }

    fn to_be_confirmed(link: &str) -> Value {
        json!({"id": "op_a1", "kind": "delete", "box_id": "box_a1",
            "status": "unconfirmed", "steps": [], "error": null,
            "confirmation": {"link": link, "expires_at": "2026-12-06T09:50:00Z"}})
    }

    const PAGE: &str = "http://127.0.0.1:4010/page?request=op_a1";

    struct Ran {
        result: Result<i32, Failure>,
        lines: Vec<String>,
    }

    /// Runs `delete` against `answers`, for a service whose links are on `PAGE`'s address.
    fn run(answers: Vec<Answer>, dir: &Path, limits: Limits) -> Ran {
        let server = replay::serve_answers(answers);
        let service = Service { url: "http://127.0.0.1:4010".into(), localhost: false };
        let client = Client::without_waits(&server.url);
        let result = delete(&client, &service, dir, limits, &mut |_| {});
        let lines = server.requests().into_iter().map(|r| r.line.replace(" HTTP/1.1", ""));
        Ran { result, lines: lines.collect() }
    }

    const LIST: &str = "GET /v1/boxes";
    const ASK: &str = "DELETE /v1/boxes/box_a1";
    const READ: &str = "GET /v1/operations/op_a1?wait_seconds=20";

    #[test]
    fn asks_waits_for_the_confirm_then_for_the_box_to_go() {
        let dir = logged_in("delete-ok");
        let none = json!(null);
        let answers = vec![
            boxes("running"),
            unconfirmed(202, PAGE),
            unconfirmed(200, PAGE),
            op(200, "running", "done", "running", &none),
            op(200, "done", "done", "done", &none),
        ];
        let ran = run(answers, &dir, LIMITS);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.lines, [LIST, ASK, READ, READ, READ]);
        assert!(!box_kept(&dir));
        // Confirmed already, from another terminal: only the rest of it is waited on.
        let dir = logged_in("delete-join");
        let answers = vec![
            boxes("deleting"),
            op(202, "running", "done", "running", &none),
            op(200, "done", "done", "done", &none),
        ];
        let ran = run(answers, &dir, LIMITS);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.lines, [LIST, ASK, READ]);
        assert!(!box_kept(&dir));
    }

    #[test]
    fn prints_a_link_only_on_the_services_own_address() {
        let service = Service { url: "http://127.0.0.1:4010".into(), localhost: false };
        let read = |link: &str| serde_json::from_value(to_be_confirmed(link)).unwrap();
        let said = to_confirm(&read(PAGE), "box_a1", &service).unwrap();
        let at = status::local_at(util::parse_ts("2026-12-06T09:50:00Z").unwrap());
        assert!(said.starts_with("To delete your box box_a1, open this link"), "{said}");
        assert!(said.contains(&format!("\n\n  {PAGE}\n\n")), "{said}");
        let open = format!("the request stays open until {at} and can still be confirmed");
        assert!(said.contains(&format!("stops waiting here: {open}")), "{said}");
        let mut none: Operation = read(PAGE);
        none.confirmation = None;
        assert!(to_confirm(&none, "box_a1", &service).is_err());
        // Nor is it waited on, and nothing of this PC's goes.
        let dir = logged_in("delete-link");
        for link in ["https://elsewhere.example/page", "http://127.0.0.1:4011/page", "/page"] {
            let ran = run(vec![boxes("running"), unconfirmed(202, link)], &dir, LIMITS);
            let e = ran.result.unwrap_err();
            assert_eq!(e.code, exit::FAILED);
            assert!(e.message.contains("can still be confirmed") && !e.message.contains(link));
            assert_eq!(ran.lines, [LIST, ASK]);
        }
        assert!(box_kept(&dir));
    }

    #[test]
    fn a_delete_that_didnt_happen_says_why_and_keeps_everything() {
        let dir = logged_in("delete-not");
        let error = |code: &str, detail: &str| json!({"code": code, "detail": detail});
        for (state, error, code, says) in [
            ("cancelled", error("declined", "You kept it."), exit::DECLINED, "You kept it."),
            ("cancelled", error("declined", ""), exit::DECLINED, "nothing was deleted"),
            ("cancelled", error("not_confirmed", "Too late."), exit::NOT_CONFIRMED, "Too late."),
            ("cancelled", error("other", "Why."), exit::FAILED, "Why."),
            ("cancelled", json!(null), exit::FAILED, "nothing was deleted"),
            ("failed", error("internal_error", "It wouldn't stop."), exit::FAILED, "wouldn't stop"),
            (
                "failed",
                error("restored", "Cut short."),
                exit::FAILED,
                "Cut short; whether your box",
            ),
            ("failed", error("restored", ""), exit::FAILED, "whether your box was deleted isn't"),
            ("failed", json!(null), exit::FAILED, "the delete failed"),
        ] {
            let answers = vec![
                boxes("running"),
                unconfirmed(202, PAGE),
                op(200, state, state, "queued", &error),
            ];
            let ran = run(answers, &dir, LIMITS);
            let e = ran.result.unwrap_err();
            assert_eq!(e.code, code, "{state}: {}", e.message);
            assert!(e.message.contains(says), "{state}: {}", e.message);
            // Never asked again by itself.
            assert_eq!(ran.lines, [LIST, ASK, READ]);
        }
        assert!(box_kept(&dir));
    }

    #[test]
    fn a_refused_delete_gives_the_services_words() {
        let dir = logged_in("delete-refused");
        for (status, code, detail) in [
            (403, "not_available", "Not available."),
            (403, "from_box", "Not from a box."),
            (409, "box_busy", "Your box is busy."),
            (409, "box_deleting", "Being deleted."),
        ] {
            let body = json!({"code": code, "detail": detail}).to_string();
            let ran = run(vec![boxes("starting"), Answer::new(status, body)], &dir, LIMITS);
            let e = ran.result.unwrap_err();
            assert_eq!((e.code, e.message.as_str()), (exit::FAILED, detail));
        }
        assert!(box_kept(&dir));
    }

    #[test]
    fn a_service_without_the_call_deletes_nothing() {
        let dir = logged_in("delete-405");
        let body = r#"{"code": "invalid_request", "detail": "Not that method."}"#;
        let ran = run(vec![boxes("stopped"), Answer::new(405, body)], &dir, LIMITS);
        let e = ran.result.unwrap_err();
        assert_eq!(e.code, exit::FAILED);
        assert_eq!(e.message, "this service doesn't offer deleting a box, so nothing was deleted");
        assert!(box_kept(&dir));
    }

    #[test]
    fn an_answer_about_something_else_stops_it_with_no_link() {
        let dir = logged_in("delete-other");
        for (field, other) in [("kind", "reboot"), ("box_id", "box_b2"), ("id", "../boxes")] {
            for status in ["unconfirmed", "done"] {
                let mut body = to_be_confirmed(PAGE);
                body["status"] = json!(status);
                body[field] = json!(other);
                let answers = vec![boxes("running"), Answer::new(202, body.to_string())];
                let ran = run(answers, &dir, LIMITS);
                let e = ran.result.unwrap_err();
                assert_eq!(e.code, exit::FAILED, "{field} {status}");
                assert!(e.message.contains("something other than deleting your box box_a1"));
                assert!(!e.message.contains(other), "{}", e.message);
                assert_eq!(ran.lines, [LIST, ASK]);
            }
        }
        assert!(box_kept(&dir));
    }

    #[test]
    fn says_where_the_link_opens() {
        for (url, opens) in [
            ("http://127.0.0.1:4010", "on this PC"),
            ("http://[::1]:4010", "on this PC"),
            ("https://localhost", "on this PC"),
            ("https://api.example.com", "on any device"),
            ("https://localhost.example.com", "on any device"),
        ] {
            let service = Service { url: url.into(), localhost: false };
            let op = serde_json::from_value(to_be_confirmed(&format!("{url}/page"))).unwrap();
            let said = to_confirm(&op, "box_a1", &service).unwrap();
            assert!(said.contains(&format!("in a browser, {opens}, and confirm")), "{said}");
        }
    }

    #[test]
    fn a_box_thats_gone_is_nothing_to_delete() {
        let dir = logged_in("delete-none");
        let ran = run(vec![no_box()], &dir, LIMITS);
        let e = ran.result.unwrap_err();
        assert_eq!((e.code, ran.lines.len()), (exit::BOX_STOPPED, 1));
        assert!(!box_kept(&dir));
        // Its first answer lost, and gone by the second.
        let dir = logged_in("delete-gone");
        let answers = vec![boxes("stopped"), Answer::new(DROP, ""), not_found(), no_box()];
        let ran = run(answers, &dir, LIMITS);
        assert_eq!(ran.result.unwrap(), 0);
        assert_eq!(ran.lines, [LIST, ASK, ASK, LIST]);
        assert!(!box_kept(&dir));
        // With the box still in the list, it isn't gone.
        let dir = logged_in("delete-unknown");
        let ran = run(vec![boxes("stopped"), not_found(), boxes("stopped")], &dir, LIMITS);
        let e = ran.result.unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (exit::FAILED, "No such box."));
        assert!(box_kept(&dir));
    }

    #[test]
    fn stops_waiting_at_each_limit_saying_whether_anything_is_deleted() {
        let dir = logged_in("delete-limits");
        let short = Duration::from_secs(3);
        let hang = || Answer::new(HANG, "");
        let limits = Limits { confirm: short, ..LIMITS };
        let ran = run(vec![boxes("running"), unconfirmed(202, PAGE), hang()], &dir, limits);
        let e = ran.result.unwrap_err();
        assert_eq!(e.code, exit::TIMED_OUT);
        assert!(e.message.contains("whether anyone did isn't known"), "{}", e.message);
        assert!(!e.message.contains("can still"), "{}", e.message);
        // The time for the delete itself starts at the confirm.
        let running = op(200, "running", "done", "running", &json!(null));
        let limits = Limits { delete: short, ..LIMITS };
        let answers = vec![boxes("running"), unconfirmed(202, PAGE), running, hang()];
        let e = run(answers, &dir, limits).result.unwrap_err();
        assert_eq!(e.code, exit::TIMED_OUT);
        assert!(e.message.starts_with("your box is still being deleted"), "{}", e.message);
        assert!(box_kept(&dir));
    }

    #[test]
    fn a_read_that_fails_says_whether_the_delete_carries_on() {
        let dir = logged_in("delete-reads");
        let lost = || Answer::new(404, r#"{"code": "not_found", "detail": "Not found."}"#);
        let failed = || Answer::new(500, r#"{"code": "internal_error", "detail": "Oops."}"#);
        let ran = run(vec![boxes("running"), unconfirmed(202, PAGE), failed()], &dir, LIMITS);
        let e = ran.result.unwrap_err();
        assert!(e.message.contains("the request stays open until"), "{}", e.message);
        assert!(!e.message.contains("carries on"), "{}", e.message);
        let running = op(200, "running", "done", "running", &json!(null));
        let answers = vec![boxes("running"), unconfirmed(202, PAGE), running, lost()];
        let e = run(answers, &dir, LIMITS).result.unwrap_err();
        assert!(e.message.contains("how the delete went isn't known"), "{}", e.message);
        assert!(!e.message.contains("carries on"), "{}", e.message);
        // Any other failure leaves it carrying on.
        let running = op(200, "running", "done", "running", &json!(null));
        let answers = vec![boxes("running"), unconfirmed(202, PAGE), running, failed()];
        let e = run(answers, &dir, LIMITS).result.unwrap_err();
        assert!(e.message.contains("the delete carries on at the service"), "{}", e.message);
        // The request's own answer lost each time.
        let mut answers = vec![boxes("running")];
        answers.extend((0..8).map(|_| Answer::new(DROP, "")));
        let e = run(answers, &dir, LIMITS).result.unwrap_err();
        assert!(e.message.contains("does nothing until it's confirmed"), "{}", e.message);
        // One already under way was confirmed.
        let mut answers = vec![boxes("deleting")];
        answers.extend((0..8).map(|_| Answer::new(DROP, "")));
        let e = run(answers, &dir, LIMITS).result.unwrap_err();
        assert!(!e.message.contains("confirmed"), "{}", e.message);
        assert!(box_kept(&dir));
    }

    #[test]
    fn a_dropped_connection_or_a_busy_service_doesnt_end_the_wait() {
        let dir = logged_in("delete-rides-out");
        let none = json!(null);
        let busy = || Answer::new(503, r#"{"code": "unavailable", "detail": "Busy."}"#);
        let answers = vec![
            boxes("running"),
            unconfirmed(202, PAGE),
            Answer::new(DROP, ""),
            busy(),
            op(200, "running", "done", "running", &none),
            busy(),
            op(200, "done", "done", "done", &none),
        ];
        let ran = run(answers, &dir, LIMITS);
        assert_eq!((ran.result.unwrap(), ran.lines.len()), (0, 7));
    }
}
