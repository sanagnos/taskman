//! `taskman remote park`: has the service keep a copy of the box's home folder and remove the
//! machine, once a person confirms it in a browser; `up` brings the box back. The sessions at work
//! on a running box are named, and the user asked, before the service is asked for anything.

use super::api::{Operation, RemoteBox};
use super::attach::the_box;
use super::auth::Session;
use super::client::{self, Client, Request};
use super::confirm::Asked;
use super::login::Pause;
use super::status::{session, state_word};
use super::up::Confirm;
use super::{Failure, Service, exit, operation, ssh, update, usage};
use crate::untrusted;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long `park` waits: for the confirm, then, from when it sees that, for the park.
#[derive(Clone, Copy)]
pub struct Limits {
    pub confirm: Duration,
    pub park: Duration,
}

/// The confirm's is past the time the service itself gives it, so its end is seen. A park can take
/// hours, so its own isn't.
pub const LIMITS: Limits =
    Limits { confirm: Duration::from_secs(12 * 60), park: Duration::from_secs(15 * 60) };

/// Which sessions on the running box are at work, by what it says: none when it can't say
/// (`update::at_work`).
pub type AtWork<'a> = &'a mut dyn FnMut(&Session) -> Result<Option<Vec<String>>, Failure>;

const PARK: Asked = Asked {
    kind: "park",
    doing: "parking",
    done: "parked",
    waits: "changes",
    undone: "your box wasn't parked",
    unseen: "your box as it is",
    untold: "your box as it is",
    no_points: "The service didn't say what a park keeps, what it loses or what it costs.",
};

const NOT_OFFERED: &str = "this service doesn't offer parking a box, so nothing was changed";

const SHOWS: &str = "`taskman remote status` shows it";

/// Refuses an agent, before anything is read or sent.
pub fn allowed(agent: bool) -> Result<(), Failure> {
    if agent {
        return Err(usage(
            "an agent can't run `taskman remote park`: it ends every session on the box, so the \
             user runs it in a terminal of their own"
                .into(),
        ));
    }
    Ok(())
}

pub fn park(
    client: &Client,
    service: &Service,
    dir: &Path,
    limits: Limits,
    pause: Pause,
    at_work: AtWork,
    confirm: Confirm,
) -> Result<i32, Failure> {
    let session = session(client, dir)?;
    let mut b = found(&session)?;
    if !settled(&b)? {
        eprintln!("Looking at what runs on your box…");
        let busy = match at_work(&session) {
            Err(f) if f.code == exit::NOT_LOGGED_IN => return Err(f),
            busy => busy,
        };
        if let Some(question) = question(&busy) {
            match confirm(&question) {
                Some(true) => {}
                Some(false) => return Err(Failure::new(exit::DECLINED, "nothing was parked")),
                None => {
                    return Err(Failure::from(format!(
                        "{} Nothing was asked of the service, as there's no terminal to ask you \
                         on: run `taskman remote park` in one",
                        who(&busy)
                    )));
                }
            }
            // It may have changed while the question stood, or be another box by now.
            let asked = std::mem::replace(&mut b, found(&session)?);
            if b.id != asked.id {
                return Err(format!(
                    "your box {} went while you were asked, and you have another now, {}: nothing \
                     was parked. Run `taskman remote park` again to park that one",
                    asked.id, b.id
                )
                .into());
            }
            settled(&b)?;
        }
    }
    if b.state == "parked" {
        eprintln!("Your box is parked already: `taskman remote up` brings it back.");
        return Ok(0);
    }
    let by = Instant::now() + limits.confirm;
    // Sent twice it does no harm: the service answers with the request already open.
    let path = format!("/v1/boxes/{}/park", b.id);
    let request = Request { by: Some(by), ..Request::repeatable("POST", &path) };
    // One under way already was confirmed.
    let under_way = b.state == "parking";
    let asked = session.call(&request);
    let answer = asked.map_err(|f| if under_way { f } else { PARK.only_asked(&f) })?;
    // A service from before the call doesn't know its address; nor does any for a box that's gone.
    if answer.status == 405 || answer.status == 404 && found(&session)?.id == b.id {
        return Err(NOT_OFFERED.into());
    }
    if answer.status == 200 && answer.read::<RemoteBox>().is_ok_and(|b| b.state == "parked") {
        eprintln!("Your box is parked already: `taskman remote up` brings it back.");
        return Ok(0);
    }
    let op: Operation = answer.read()?;
    PARK.check(&op, &b.id)?;
    let op = PARK.confirmed(&session, op, &b.id, service, by, &mut *pause)?;
    if !op.ended() {
        eprintln!("{}:", operation::waiting("Parking your box", "park"));
    }
    let op = match operation::wait(&session, op, "park", Instant::now() + limits.park, pause)? {
        Ok(op) => op,
        Err(unfinished) => {
            let now = if unfinished.failing {
                "a step of the park failed, and the service is still busy with it: `taskman \
                 remote status` shows your box as it is"
            } else {
                "your box is still being parked, which can take hours and carries on without \
                 taskman: `taskman remote status` says how far it is"
            };
            return Err(Failure::new(exit::TIMED_OUT, unfinished.said(now)));
        }
    };
    if op.status != "done" {
        return Err(PARK.not_done(&op));
    }
    parked(&session, &b.id, dir)
}

/// The end of a park that's done, by the box read again: with this PC asleep during the wait, the
/// box may have been brought back since, and the files to reach it by written anew.
fn parked(session: &Session, id: &str, dir: &Path) -> Result<i32, Failure> {
    let now = match the_box(session, Some(Instant::now() + client::BRIEF)) {
        Ok(Some(b)) if b.id == id && b.state == "parked" => {
            // The machine is gone, and its address may be another's next.
            ssh::box_gone(dir);
            eprintln!("Your box {id} is parked: `taskman remote up` brings it back.");
            return Ok(0);
        }
        Ok(Some(b)) if b.id == id => format!("your box is {} now", state_word(&b.state)),
        Ok(_) => format!("your box {id} is gone since"),
        Err(f) => {
            let why = f.message.trim_end_matches('.');
            let said = format!("how your box is now couldn't be read: {why}");
            return Err(Failure::new(f.code, format!("the park is done, but {said}; {SHOWS}")));
        }
    };
    Err(format!("the park is done, but {now}: {SHOWS}").into())
}

fn found(session: &Session) -> Result<RemoteBox, Failure> {
    the_box(session, Some(Instant::now() + client::BRIEF))?.ok_or_else(|| {
        Failure::new(exit::BOX_STOPPED, "you have no box, so there's nothing to park")
    })
}

/// Whether nothing runs on box `b` that a park would end. One between two states is refused: it may
/// run by the time the service is asked, its sessions not named.
fn settled(b: &RemoteBox) -> Result<bool, Failure> {
    match b.state.as_str() {
        "stopped" | "parking" | "parked" => Ok(true),
        "creating" | "starting" | "replacing" | "stopping" | "deleting" => {
            Err(Failure::from(format!(
                "your box is {}, so it can't be parked now: `taskman remote status` says when \
                 that's done",
                state_word(&b.state)
            )))
        }
        _ => Ok(false),
    }
}

/// What the box says of its sessions, or that it couldn't, and why.
fn who(busy: &Result<Option<Vec<String>>, Failure>) -> String {
    match busy {
        Ok(busy) => update::who(busy.as_deref()),
        Err(f) => {
            let why = untrusted::line(&f.message);
            format!("{} ({}).", update::who(None).trim_end_matches('.'), why.trim_end_matches('.'))
        }
    }
}

/// What to ask before the service is asked to park a box with these sessions `busy`; none with
/// nothing at work, as the page asks all the same.
fn question(busy: &Result<Option<Vec<String>>, Failure>) -> Option<String> {
    if matches!(busy, Ok(Some(busy)) if busy.is_empty()) {
        return None;
    }
    Some(format!(
        "{}\nA park ends every session there and its background tasks, and a turn that's cut off \
         isn't carried on.\n\
         Ask the service to park your box? You still confirm it in a browser. [y/N] ",
        who(busy)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::{Kept, Login};
    use crate::replay::{self, Answer, DROP, HANG};
    use crate::store;
    use serde_json::{Value, json};
    use std::path::PathBuf;

    const OF_THE_BOX: [&str; 3] = ["id_ed25519-cert.pub", "known_hosts", "ssh_config"];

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

    fn box_kept(dir: &Path) -> bool {
        OF_THE_BOX.iter().all(|f| dir.join(f).exists())
    }

    fn boxes(state: &str) -> Answer {
        Answer::new(200, json!({"boxes": [{"id": "box_a1", "state": state}]}).to_string())
    }

    fn another(state: &str) -> Answer {
        Answer::new(200, json!({"boxes": [{"id": "box_b2", "state": state}]}).to_string())
    }

    fn no_box() -> Answer {
        Answer::new(200, r#"{"boxes": []}"#)
    }

    fn problem(status: u16, code: &str, detail: &str) -> Answer {
        let body = json!({"code": code, "detail": detail, "operation_id": "op_b2"});
        Answer::new(status, body.to_string())
    }

    fn body(state: &str, error: &Value) -> Value {
        json!({"id": "op_a1", "kind": "park", "box_id": "box_a1", "status": state, "steps": [],
            "error": error})
    }

    fn op(state: &str) -> Answer {
        Answer::new(200, body(state, &json!(null)).to_string())
    }

    fn unconfirmed() -> Answer {
        let mut op = body("unconfirmed", &json!(null));
        op["confirmation"] = json!({"link": "http://127.0.0.1:4010/page",
            "expires_at": "2026-12-06T09:50:00Z", "points": ["Kept: this.", "Lost: that."]});
        Answer::new(202, op.to_string())
    }

    struct Ran {
        result: Result<i32, Failure>,
        lines: Vec<String>,
        questions: Vec<String>,
    }

    type Busy = Result<Option<Vec<String>>, Failure>;

    /// Runs `park` against `answers`, for a box that says `busy` of its sessions, each question
    /// answered with `reply`.
    fn run(
        answers: Vec<Answer>,
        dir: &Path,
        limits: Limits,
        busy: Busy,
        reply: Option<bool>,
    ) -> Ran {
        let server = replay::serve_answers(answers);
        let service = Service { url: "http://127.0.0.1:4010".into(), localhost: false };
        let (mut questions, mut busy) = (Vec::new(), Some(busy));
        let result = park(
            &Client::without_waits(&server.url),
            &service,
            dir,
            limits,
            &mut |_| {},
            &mut |_| busy.take().expect("asked the box twice, or one that doesn't run"),
            &mut |q| {
                questions.push(q.to_string());
                reply
            },
        );
        let lines = server.requests().into_iter().map(|r| r.line.replace(" HTTP/1.1", ""));
        Ran { result, lines: lines.collect(), questions }
    }

    /// `run` for a box with nothing at work.
    fn idle(answers: Vec<Answer>, dir: &Path) -> Ran {
        let ran = run(answers, dir, LIMITS, Ok(Some(vec![])), None);
        assert_eq!(ran.questions.len(), 0);
        ran
    }

    const LIST: &str = "GET /v1/boxes";
    const ASK: &str = "POST /v1/boxes/box_a1/park";
    const READ: &str = "GET /v1/operations/op_a1?wait_seconds=20";

    #[test]
    fn asks_waits_for_the_confirm_then_for_the_park() {
        for state in ["running", "stopped"] {
            let dir = logged_in("park-ok");
            let ran = idle(
                vec![boxes(state), unconfirmed(), op("running"), op("done"), boxes("parked")],
                &dir,
            );
            assert_eq!((ran.result, box_kept(&dir)), (Ok(0), false));
            assert_eq!(ran.lines, [LIST, ASK, READ, READ, LIST]);
        }
        // Under way already: joined.
        let dir = logged_in("park-join");
        let ran = idle(vec![boxes("parking"), op("running"), op("done"), boxes("parked")], &dir);
        assert_eq!((ran.result, ran.lines.len()), (Ok(0), 4));
        // Parked already, by the list or since.
        let ran = idle(vec![boxes("parked")], &dir);
        assert_eq!((ran.result, ran.lines.len()), (Ok(0), 1));
        let parked = Answer::new(200, r#"{"id": "box_a1", "state": "parked"}"#);
        assert_eq!(idle(vec![boxes("stopped"), parked], &dir).result, Ok(0));
    }

    #[test]
    fn a_box_that_changed_since_its_park_is_never_said_to_be_parked() {
        let dir = logged_in("park-since");
        for (now, says) in [
            (boxes("running"), "the park is done, but your box is running now"),
            (no_box(), "the park is done, but your box box_a1 is gone since"),
            (another("parked"), "the park is done, but your box box_a1 is gone since"),
            (Answer::new(200, "{"), "the park is done, but how your box is now couldn't be read"),
        ] {
            let ran = idle(vec![boxes("stopped"), unconfirmed(), op("done"), now], &dir);
            let e = ran.result.unwrap_err();
            assert_eq!(e.code, exit::FAILED);
            assert!(e.message.starts_with(says), "{}", e.message);
        }
        // What an attach since then may have written.
        assert!(box_kept(&dir));
    }

    #[test]
    fn names_what_is_at_work_before_the_service_is_asked() {
        let dir = logged_in("park-busy");
        let busy = || Ok(Some(vec!["ENG-52 (acme) is working".to_string()]));
        // A yes: the box is looked at again first.
        let answers =
            vec![boxes("running"), boxes("running"), unconfirmed(), op("done"), boxes("parked")];
        let ran = run(answers, &dir, LIMITS, busy(), Some(true));
        assert_eq!(
            (ran.result, ran.lines),
            (Ok(0), [LIST, LIST, ASK, READ, LIST].map(String::from).into())
        );
        assert!(ran.questions[0].starts_with("On your box, ENG-52 (acme) is working.\n"));
        // Parked, or gone, while the question stood.
        let ran = run(vec![boxes("running"), boxes("parked")], &dir, LIMITS, busy(), Some(true));
        assert_eq!((ran.result, ran.lines.len()), (Ok(0), 2));
        let ran = run(vec![boxes("running"), no_box()], &dir, LIMITS, busy(), Some(true));
        assert_eq!(ran.result.unwrap_err().code, exit::BOX_STOPPED);
        // Another box by then: its sessions weren't named.
        let ran = run(vec![boxes("running"), another("running")], &dir, LIMITS, busy(), Some(true));
        let e = ran.result.unwrap_err();
        assert_eq!((e.code, ran.lines.len()), (exit::FAILED, 2));
        assert!(e.message.contains("you have another now, box_b2: nothing was parked"));
        // A no, and nobody to ask: nothing is asked of the service.
        for (reply, code) in [(Some(false), exit::DECLINED), (None, exit::FAILED)] {
            for busy in [busy(), Ok(None), Err(Failure::from("no\nssh."))] {
                let ran = run(vec![boxes("running")], &dir, LIMITS, busy, reply);
                assert_eq!((ran.result.unwrap_err().code, ran.lines.len()), (code, 1));
                assert_eq!(ran.questions.len(), 1);
            }
        }
        // A box that can't say is asked about, with why.
        let said = question(&Err(Failure::from("no\nssh."))).unwrap();
        let why = "Your box couldn't say which of its sessions are working (no ssh).\n";
        assert!(said.starts_with(why), "{said}");
        // So is one in a state this taskman doesn't know; one between two states is refused.
        let ran = run(vec![boxes("napping")], &dir, LIMITS, Ok(None), Some(false));
        assert_eq!(ran.questions.len(), 1);
        for state in ["creating", "starting", "replacing", "stopping", "deleting"] {
            let ran = idle(vec![boxes(state)], &dir);
            assert_eq!((ran.result.unwrap_err().code, ran.lines.len()), (exit::FAILED, 1));
        }
        assert!(allowed(false).is_ok());
        assert_eq!(allowed(true).unwrap_err().code, exit::USAGE);
    }

    #[test]
    fn a_service_without_parking_changes_nothing() {
        let dir = logged_in("park-none");
        for answers in [
            vec![boxes("stopped"), problem(404, "not_found", "Not found."), boxes("stopped")],
            vec![boxes("stopped"), problem(405, "invalid_request", "Not that method.")],
        ] {
            let e = idle(answers, &dir).result.unwrap_err();
            assert_eq!((e.code, e.message.as_str()), (exit::FAILED, NOT_OFFERED));
        }
        // Gone meanwhile, a 404 says nothing of the service.
        let answers = vec![boxes("stopped"), problem(404, "not_found", "Not found."), no_box()];
        assert_eq!(idle(answers, &dir).result.unwrap_err().code, exit::BOX_STOPPED);
        // Its own words otherwise, and never another request's link or end.
        for (status, code) in
            [(403, "not_available"), (409, "box_busy"), (409, "confirmation_open")]
        {
            let ran = idle(vec![boxes("stopped"), problem(status, code, "Its words.")], &dir);
            let e = ran.result.unwrap_err();
            assert_eq!((e.code, &*e.message, ran.lines.len()), (exit::FAILED, "Its words.", 2));
        }
        assert!(box_kept(&dir));
    }

    #[test]
    fn a_delete_is_never_taken_for_a_park() {
        let dir = logged_in("park-delete");
        for (field, other) in [("kind", "delete"), ("box_id", "box_b2"), ("id", "../boxes")] {
            for state in ["unconfirmed", "running", "done"] {
                let mut op = body(state, &json!(null));
                op[field] = other.into();
                let ran = idle(vec![boxes("stopped"), Answer::new(202, op.to_string())], &dir);
                let e = ran.result.unwrap_err();
                assert!(e.message.contains("other than parking your box"), "{}", e.message);
                assert_eq!(ran.lines, [LIST, ASK]);
            }
        }
        assert!(box_kept(&dir));
    }

    #[test]
    fn a_park_that_didnt_happen_says_what_is_known() {
        let dir = logged_in("park-not");
        for (state, code, detail, exit, says) in [
            ("cancelled", "declined", "", exit::DECLINED, "so your box wasn't parked"),
            ("cancelled", "not_confirmed", "Too late.", exit::NOT_CONFIRMED, "Too late."),
            ("failed", "copy_failed", "No copy.", exit::FAILED, "No copy."),
            ("failed", "restored", "", exit::FAILED, "whether your box was parked isn't known"),
        ] {
            let ended = body(state, &json!({"code": code, "detail": detail}));
            let ended = Answer::new(200, ended.to_string());
            let e = idle(vec![boxes("stopped"), unconfirmed(), ended], &dir).result.unwrap_err();
            assert_eq!(e.code, exit, "{}", e.message);
            assert!(e.message.contains(says) && !e.message.contains("stopped"), "{}", e.message);
        }
        // The request's answer lost each time: it does nothing by itself.
        let mut answers = vec![boxes("stopped")];
        answers.extend((0..8).map(|_| Answer::new(DROP, "")));
        let e = idle(answers, &dir).result.unwrap_err();
        assert!(e.message.contains("a park does nothing until it's confirmed"), "{}", e.message);
        assert!(box_kept(&dir));
    }

    #[test]
    fn stops_waiting_at_each_limit_and_never_says_it_failed() {
        let dir = logged_in("park-limits");
        let short = Duration::from_secs(2);
        let hang = || Answer::new(HANG, "");
        let ends = |limits, answers| {
            let e = run(answers, &dir, limits, Ok(Some(vec![])), None).result.unwrap_err();
            assert_eq!(e.code, exit::TIMED_OUT);
            e.message
        };
        let limits = Limits { confirm: short, ..LIMITS };
        let said = ends(limits, vec![boxes("stopped"), unconfirmed(), hang()]);
        assert!(said.contains("whether anyone did isn't known"), "{said}");
        let limits = Limits { park: short, ..LIMITS };
        let said = ends(limits, vec![boxes("stopped"), unconfirmed(), op("running"), hang()]);
        assert!(said.starts_with("your box is still being parked, which can take hours"), "{said}");
        assert!(box_kept(&dir));
    }
}
