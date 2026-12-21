//! `taskman remote stop`: stops the box cleanly and waits until it has stopped. Its drives stay.
//! A stop asked for while the box starts waits for the start to end; a later start cancels it, and
//! after a start or a create that failed there may be nothing left to stop.

use super::api::{Operation, RemoteBox};
use super::attach::the_box;
use super::auth::Session;
use super::client::{self, Client, Request};
use super::login::Pause;
use super::status::{session, state_word};
use super::{Failure, exit, operation};
use std::path::Path;
use std::time::{Duration, Instant};

pub fn stop(client: &Client, dir: &Path, limit: Duration, pause: Pause) -> Result<i32, Failure> {
    let session = session(client, dir)?;
    // Every call counts against the one limit: the list and the stop's own as much as the wait.
    let by = Instant::now() + limit;
    let Some(b) = the_box(&session, Some(by))? else {
        eprintln!("You have no box, so there's nothing to stop.");
        return Ok(0);
    };
    if b.state == "stopped" {
        eprintln!("Your box is stopped already.");
        return Ok(0);
    }
    if b.state == "parked" {
        eprintln!("{PARKED}");
        return Ok(0);
    }
    // It names the end state, so sending it twice does no harm.
    let path = format!("/v1/boxes/{}/stop", b.id);
    let answer = session.call(&Request { by: Some(by), ..Request::repeatable("POST", &path) })?;
    match answer.status {
        200 => {
            let state = answer.read::<RemoteBox>().map(|b| b.state).unwrap_or_default();
            let said = match state.as_str() {
                "stopped" => "Your box is stopped already.",
                "parked" => PARKED,
                _ => {
                    return Err(Failure::from(
                        "the service has nothing to stop, but didn't say how your box is: \
                         `taskman remote status` shows it",
                    ));
                }
            };
            eprintln!("{said}");
            return Ok(0);
        }
        202 => {}
        _ => return Err(answer.problem().into()),
    }
    let op: Operation = answer.read()?;
    let queued = op.status == "queued";
    let line =
        if queued { "Your box stops once what it's doing now ends" } else { "Stopping your box" };
    eprintln!("{}:", operation::waiting(line, "stop"));
    let op = match operation::wait(&session, op, "stop", by, pause)? {
        Ok(op) => op,
        Err(unfinished) => {
            let now = if queued {
                "your box stops once what it's doing now ends"
            } else {
                "your box is still stopping"
            };
            return Err(Failure::new(
                exit::TIMED_OUT,
                unfinished.said(&format!(
                    "{now}, and that carries on without taskman: `taskman remote status` says \
                     when it has stopped"
                )),
            ));
        }
    };
    match op.status.as_str() {
        "done" => {}
        "cancelled" => {
            return Err(Failure::from(
                "a later start cancelled the stop: `taskman remote status` shows how your box is, \
                 and `taskman remote stop` again stops it",
            ));
        }
        _ => return Err(operation::failure(&op, "stop")),
    }
    if queued {
        return left(&session);
    }
    eprintln!("{STOPPED}");
    Ok(0)
}

const STOPPED: &str = "Your box is stopped. Its drives are kept.";
const PARKED: &str = "Your box is parked, so there's nothing to stop.";

/// What a stop that waited for another action left, read from the box: the stop is done too when
/// that action failed and left nothing to stop: no box after a create, a parked one after a start
/// that would have brought it back.
fn left(session: &Session) -> Result<i32, Failure> {
    let b = the_box(session, Some(Instant::now() + client::BRIEF)).map_err(|f| {
        let why = f.message.trim_end_matches('.');
        Failure::new(
            f.code,
            format!(
                "the stop is done, but what became of your box couldn't be read: {why}; `taskman \
                 remote status` shows it"
            ),
        )
    })?;
    match b.as_ref().map(|b| b.state.as_str()) {
        None => eprintln!("There's nothing left to stop: you have no box any more."),
        Some("stopped") => eprintln!("{STOPPED}"),
        Some("parked") => eprintln!("{PARKED}"),
        Some(state) => {
            return Err(Failure::from(format!(
                "the stop is done, but your box is {} now: `taskman remote status` says more",
                state_word(state)
            )));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::auth::{self, Called};
    use crate::remote::auth::{Kept, Login};
    use crate::remote::ssh;
    use crate::remote::status::session;
    use crate::replay;
    use crate::store;

    fn logged_in(name: &str) -> std::path::PathBuf {
        let dir = store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        ssh::stub_keygen();
        ssh::public_key(&dir).unwrap();
        let tokens = serde_json::json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_r"});
        Login::new(&dir, Kept::File)
            .at(crate::remote::client::TEST_SERVICE)
            .save(&serde_json::from_value(tokens).unwrap())
            .unwrap();
        dir
    }

    fn boxes(state: &str) -> String {
        serde_json::json!({"boxes": [{"id": "box_a1", "state": state}]}).to_string()
    }

    fn op(status: &str, step: &str) -> String {
        serde_json::json!({"id": "op_a1", "kind": "stop", "box_id": "box_a1", "status": status,
            "created_at": "2026-12-06T09:30:00Z", "ended_at": null,
            "steps": [{"name": "step_a", "summary": "Doing step A", "status": step,
                "started_at": null, "ended_at": null}],
            "error": null})
        .to_string()
    }

    fn run(
        answers: Vec<replay::Answer>,
        dir: &Path,
        limit: Duration,
    ) -> (Result<i32, Failure>, Vec<replay::Request>) {
        let (r, got, _) = run_paced(answers, dir, limit);
        (r, got)
    }

    /// `run`, with how many times it paused between reads.
    fn run_paced(
        answers: Vec<replay::Answer>,
        dir: &Path,
        limit: Duration,
    ) -> (Result<i32, Failure>, Vec<replay::Request>, usize) {
        let server = replay::serve_answers(answers);
        let mut pauses = 0;
        let r = stop(&Client::without_waits(&server.url), dir, limit, &mut |_| pauses += 1);
        (r, server.requests(), pauses)
    }

    #[test]
    fn stops_the_box_and_waits_on_the_operation() {
        let dir = logged_in("stop-ok");
        let answers = vec![
            replay::Answer::new(200, boxes("running")),
            replay::Answer::new(202, op("running", "running"))
                .header("Location", "http://elsewhere.example/v1/operations/op_b2"),
            replay::Answer::new(200, op("running", "running")).header("ETag", "\"2\""),
            replay::Answer::new(304, ""),
            replay::Answer::new(200, op("done", "done")),
        ];
        let (r, got, pauses) = run_paced(answers, &dir, operation::LIMIT);
        assert_eq!(r.unwrap(), 0);
        // The service answered each read at once with nothing new: a second between them.
        assert_eq!(pauses, 2);
        assert_eq!(got[1].line, "POST /v1/boxes/box_a1/stop HTTP/1.1");
        // The id from the body, never the Location.
        assert_eq!(got[2].line, "GET /v1/operations/op_a1?wait_seconds=20 HTTP/1.1");
        assert_eq!(got[2].header("if-none-match"), None);
        assert_eq!(got[3].header("if-none-match"), Some("\"2\""));
        assert_eq!(got[4].header("if-none-match"), Some("\"2\""));
        assert_eq!(got.len(), 5);
    }

    #[test]
    fn reads_at_most_once_a_second_and_a_failure_says_the_stop_carries_on() {
        let dir = logged_in("stop-floor");
        // Bodies that change at once each time: a second between reads all the same.
        let answers = vec![
            replay::Answer::new(200, boxes("running")),
            replay::Answer::new(202, op("running", "queued")),
            replay::Answer::new(200, op("running", "running")),
            replay::Answer::new(200, op("running", "done")),
            replay::Answer::new(200, op("done", "done")),
        ];
        let (r, _, pauses) = run_paced(answers, &dir, operation::LIMIT);
        assert_eq!((r.unwrap(), pauses), (0, 2));
        let answers = vec![
            replay::Answer::new(200, boxes("running")),
            replay::Answer::new(202, op("running", "running")),
            replay::Answer::new(500, r#"{"code": "internal_error", "detail": "Oops."}"#),
        ];
        let (r, _) = run(answers, &dir, operation::LIMIT);
        let e = r.unwrap_err();
        assert!(e.message.contains("the stop carries on at the service"), "{}", e.message);
        // One the service doesn't know may not.
        let answers = vec![
            replay::Answer::new(200, boxes("running")),
            replay::Answer::new(202, op("running", "running")),
            replay::Answer::new(404, r#"{"code": "not_found", "detail": "Not found."}"#),
        ];
        let (r, _) = run(answers, &dir, operation::LIMIT);
        let e = r.unwrap_err();
        assert!(e.message.contains("how the stop went isn't known"), "{}", e.message);
        assert!(!e.message.contains("carries on"), "{}", e.message);
        // An end this taskman doesn't know is said as it is.
        let answers = vec![
            replay::Answer::new(200, boxes("running")),
            replay::Answer::new(202, op("running", "running")),
            replay::Answer::new(
                200,
                op("superseded", "done")
                    .replace("\"ended_at\":null", "\"ended_at\":\"2026-12-06T09:30:09Z\""),
            ),
        ];
        let (r, _) = run(answers, &dir, operation::LIMIT);
        let e = r.unwrap_err();
        assert!(e.message.contains("the stop ended as \"superseded\""), "{}", e.message);
    }

    #[test]
    fn rides_out_a_busy_service_until_the_deadline_and_no_further() {
        let dir = logged_in("stop-busy");
        // A busy answer with 50 s left: tried again.
        let answers = vec![
            replay::Answer::new(200, boxes("running")),
            replay::Answer::new(202, op("running", "running")),
            replay::Answer::new(503, r#"{"code": "unavailable", "detail": "Busy."}"#)
                .header("Retry-After", "1"),
            replay::Answer::new(200, op("done", "done")),
        ];
        let (r, got) = run(answers, &dir, Duration::from_secs(50));
        assert_eq!(r.unwrap(), 0);
        assert_eq!(got.len(), 4);
        // A service that never answers: the wait ends at its deadline, exit 7, not a read later.
        let answers = vec![
            replay::Answer::new(200, boxes("running")),
            replay::Answer::new(202, op("running", "running")),
            replay::Answer::new(replay::HANG, ""),
        ];
        let started = std::time::Instant::now();
        let (r, _) = run(answers, &dir, Duration::from_secs(2));
        assert_eq!(r.unwrap_err().code, exit::TIMED_OUT);
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        // The stop's own call too counts against the limit.
        let answers =
            vec![replay::Answer::new(200, boxes("running")), replay::Answer::new(replay::HANG, "")];
        let started = std::time::Instant::now();
        let (r, _) = run(answers, &dir, Duration::from_secs(2));
        let e = r.unwrap_err();
        assert_eq!(e.code, exit::TIMED_OUT, "{}", e.message);
        assert!(e.message.contains("`taskman remote status`"), "{}", e.message);
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    /// What a wait on a running stop did, for a login whose access token runs out in `expires_in`
    /// seconds: its end, the requests, the pauses (none taken), and the login's folder.
    struct Renewing {
        r: Result<Result<Operation, operation::Unfinished>, Failure>,
        got: Vec<replay::Request>,
        pauses: Vec<Duration>,
        dir: std::path::PathBuf,
    }

    /// A login in `name` whose access token lasts `lasts` seconds, with `left` of them left.
    fn login_running_out(name: &str, lasts: u64, left: i64) -> std::path::PathBuf {
        let dir = store::scratch::dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        let tokens = serde_json::json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": lasts, "refresh_token": "secret_r"});
        let login = Login::new(&dir, Kept::File).at(crate::remote::client::TEST_SERVICE);
        login.save(&serde_json::from_value(tokens).unwrap()).unwrap();
        login.runs_out_in(left);
        dir
    }

    fn wait_renewing(
        name: &str,
        expires_in: u64,
        answers: Vec<replay::Answer>,
        limit: Duration,
    ) -> Renewing {
        let dir = login_running_out(name, expires_in, i64::try_from(expires_in).unwrap());
        let server = replay::serve_answers(answers);
        let client = Client::without_waits(&server.url);
        let session = session(&client, &dir).unwrap();
        let op = serde_json::from_str(&op("running", "running")).unwrap();
        let by = std::time::Instant::now() + limit;
        let mut pauses = Vec::new();
        let r = operation::wait(&session, op, "stop", by, &mut |d| pauses.push(d));
        Renewing { r, got: server.requests(), pauses, dir }
    }

    fn renewed() -> replay::Answer {
        let renewed = serde_json::json!({"access_token": "secret_b", "token_type": "Bearer",
            "expires_in": 3600, "refresh_token": "secret_s"});
        replay::Answer::new(200, renewed.to_string())
    }

    fn lines(got: &[replay::Request]) -> Vec<&str> {
        got.iter().map(|g| g.line.as_str()).collect()
    }

    const RENEW: &str = "POST /v1/auth/token HTTP/1.1";
    const READ: &str = "GET /v1/operations/op_a1?wait_seconds=20 HTTP/1.1";

    thread_local! {
        /// The waits a test's client made: noted, not slept.
        static WAITS: std::cell::RefCell<Vec<Duration>> = const { std::cell::RefCell::new(vec![]) };
    }

    /// `stop` with `limit` for a login whose token lasts an hour and has `left` seconds left;
    /// with the requests and the client's waits.
    fn stop_renewing(
        name: &str,
        left: i64,
        answers: Vec<replay::Answer>,
        limit: Duration,
    ) -> (Result<i32, Failure>, Vec<replay::Request>, Vec<Duration>) {
        let dir = login_running_out(name, 3600, left);
        let server = replay::serve_answers(answers);
        let client = Client::pausing(&server.url, |d| WAITS.with(|w| w.borrow_mut().push(d)));
        let r = stop(&client, &dir, limit, &mut |_| {});
        (r, server.requests(), WAITS.with(|w| w.borrow_mut().drain(..).collect()))
    }

    const LIST: &str = "GET /v1/boxes HTTP/1.1";

    #[test]
    fn renews_up_front_a_login_that_wouldnt_last_the_wait() {
        // Fresh now, but not for the whole wait and the margin: renewed at the first call.
        let stopped = replay::Answer::new(200, boxes("stopped"));
        let (r, got, _) =
            stop_renewing("stop-renew-ahead", 150, vec![renewed(), stopped], operation::LIMIT);
        assert_eq!(r.unwrap(), 0);
        assert_eq!(lines(&got), [RENEW, LIST]);
        assert_eq!(got[1].header("authorization"), Some("Bearer secret_b"));
        // Lasting a short wait and its margin: used as it is.
        let stopped = replay::Answer::new(200, boxes("stopped"));
        let (_, got, _) =
            stop_renewing("stop-renew-lasts", 150, vec![stopped], Duration::from_secs(30));
        assert_eq!(lines(&got), [LIST]);
        // A token the service sends for less than the wait and the margin would be renewed at
        // every call: it's renewed near its end, as without a wait.
        let answers = vec![replay::Answer::new(200, op("done", "done"))];
        let w = wait_renewing("stop-renew-short", 150, answers, operation::LIMIT);
        assert_eq!(w.r.unwrap().unwrap().status, "done");
        assert_eq!(lines(&w.got), [READ]);
    }

    #[test]
    fn an_up_front_renewal_rides_out_the_network_and_a_busy_service() {
        let stopped = || replay::Answer::new(200, boxes("stopped"));
        // Lost, sent again and lost again: tried again within the action, with the same token.
        let answers = vec![
            replay::Answer::new(replay::DROP, ""),
            replay::Answer::new(replay::DROP, ""),
            renewed(),
            stopped(),
        ];
        let (r, got, _) = stop_renewing("stop-ahead-lost", 150, answers, operation::LIMIT);
        assert_eq!(r.unwrap(), 0);
        assert_eq!(lines(&got), [RENEW, RENEW, RENEW, LIST]);
        assert!(got[..3].iter().all(|g| g.body.contains("refresh_token=secret_r")));
        // Busy: as long as it asked before renewing again.
        let busy = r#"{"error": "temporarily_unavailable"}"#;
        let answers = vec![
            replay::Answer::new(503, busy).header("Retry-After", "7"),
            replay::Answer::new(503, busy).header("Retry-After", "7"),
            renewed(),
            stopped(),
        ];
        let (r, got, waits) = stop_renewing("stop-ahead-busy", 150, answers, operation::LIMIT);
        assert_eq!(r.unwrap(), 0);
        assert_eq!(lines(&got), [RENEW, RENEW, RENEW, LIST]);
        assert_eq!(waits, [Duration::from_secs(7), Duration::from_secs(7)]);
        // Asking for longer than the time left: what the service said, at once.
        let answers = vec![replay::Answer::new(503, busy).header("Retry-After", "300")];
        let (r, got, waits) = stop_renewing("stop-ahead-long", 30, answers, Duration::from_secs(5));
        let e = r.unwrap_err();
        assert_eq!(e.code, exit::FAILED, "{}", e.message);
        assert!(e.message.contains("try again in 5 min"), "{}", e.message);
        assert_eq!((got.len(), waits.len()), (1, 0));
    }

    #[test]
    fn an_up_front_renewal_lost_until_the_time_is_up_says_why_with_exit_7() {
        let dir = login_running_out("stop-ahead-late", 3600, 30);
        let answers = (0..10).map(|_| replay::Answer::new(replay::DROP, "")).collect();
        let server = replay::serve_answers(answers);
        let client = Client::pausing(&server.url, std::thread::sleep);
        let started = std::time::Instant::now();
        let e = stop(&client, &dir, Duration::from_secs(3), &mut |_| {}).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert_eq!(e.code, exit::TIMED_OUT, "{}", e.message);
        assert!(e.message.starts_with("taskman stopped waiting: "), "{}", e.message);
        let got = server.requests();
        assert!(got.len() >= 3 && got.iter().all(|g| g.line == RENEW), "{:?}", lines(&got));
    }

    #[test]
    fn a_service_out_of_reach_says_so_at_once() {
        // Nothing listens on port 1: the client's own tries, then the network's words, exit 1,
        // not a silent wait to the deadline.
        let dir = logged_in("stop-out-of-reach");
        let client = Client::without_waits("http://127.0.0.1:1");
        let started = std::time::Instant::now();
        let e = stop(&client, &dir, operation::LIMIT, &mut |_| {}).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert_eq!(e.code, exit::FAILED, "{}", e.message);
        assert!(e.message.contains("127.0.0.1:1"), "{}", e.message);
    }

    #[test]
    fn a_renewal_lost_then_unsent_is_tried_again_till_the_deadline() {
        // The first try reached the service, which may have renewed the login and spent the
        // token; the second couldn't go out (the listener has gone). Only another try within the
        // grace keeps the login, so it isn't a failure at once.
        let dir = login_running_out("stop-lost-then-unsent", 3600, -600);
        let server = replay::serve_answers(vec![replay::Answer::new(replay::DROP, "")]);
        let client = Client::pausing(&server.url, std::thread::sleep);
        let started = std::time::Instant::now();
        let e = stop(&client, &dir, Duration::from_secs(4), &mut |_| {}).unwrap_err();
        assert!(started.elapsed() >= Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(e.code, exit::TIMED_OUT, "{}", e.message);
        assert!(e.message.starts_with("taskman stopped waiting: "), "{}", e.message);
        assert!(e.message.ends_with(&format!("\n{}", auth::MAY_HAVE_ENDED)), "{}", e.message);
        assert_eq!(lines(&server.requests()), [RENEW]);
    }

    #[test]
    fn a_service_failure_after_a_renewal_it_may_have_taken_is_tried_again() {
        let stopped = replay::Answer::new(200, boxes("stopped"));
        let failed = r#"{"error": "server_error"}"#;
        let answers = vec![
            replay::Answer::new(replay::DROP, ""),
            replay::Answer::new(500, failed),
            renewed(),
            stopped,
        ];
        let (r, got, _) = stop_renewing("stop-lost-then-500", -600, answers, operation::LIMIT);
        assert_eq!(r.unwrap(), 0);
        assert_eq!(lines(&got), [RENEW, RENEW, RENEW, LIST]);
        // Without a lost one before it, a 500 is the service's answer, at once.
        let answers = vec![replay::Answer::new(500, failed), replay::Answer::new(500, failed)];
        let (r, got, _) = stop_renewing("stop-500-twice", -600, answers, operation::LIMIT);
        let e = r.unwrap_err();
        assert_eq!(e.code, exit::FAILED, "{}", e.message);
        assert!(!e.message.contains(auth::MAY_HAVE_ENDED), "{}", e.message);
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn a_renewal_that_came_back_unreadable_says_the_login_may_have_ended() {
        // The service renewed it, and the new pair is lost: nothing to try again with.
        let answers =
            vec![replay::Answer::new(replay::DROP, ""), replay::Answer::new(200, "{\"access")];
        let (r, got, _) = stop_renewing("stop-renewal-unreadable", -600, answers, operation::LIMIT);
        let e = r.unwrap_err();
        assert_eq!(e.code, exit::FAILED, "{}", e.message);
        assert!(e.message.ends_with(&format!("\n{}", auth::MAY_HAVE_ENDED)), "{}", e.message);
        assert_eq!(lines(&got), [RENEW, RENEW]);
    }

    #[test]
    fn a_wait_that_runs_out_says_why_its_last_read_failed() {
        let dir = logged_in("stop-wait-last-failure");
        let busy = r#"{"code": "busy", "detail": "Busy, try again."}"#;
        let server = replay::serve_answers(vec![
            replay::Answer::new(503, busy).header("Retry-After", "1"),
            replay::Answer::new(503, busy).header("Retry-After", "1"),
            replay::Answer::new(503, busy).header("Retry-After", "1"),
        ]);
        let client = Client::without_waits(&server.url);
        let session = session(&client, &dir).unwrap();
        let op = serde_json::from_str(&op("running", "running")).unwrap();
        let by = std::time::Instant::now() + Duration::from_millis(2500);
        let r = operation::wait(&session, op, "stop", by, &mut |d| std::thread::sleep(d));
        let said = r.unwrap().unwrap_err().said("still stopping");
        assert!(said.starts_with("still stopping\nthe last read failed: "), "{said}");
        assert!(!said.contains("try again in"), "{said}");
        assert!(!said.contains(auth::MAY_HAVE_ENDED), "{said}");
    }

    #[test]
    fn the_wait_renews_again_after_a_401_to_a_token_that_was_read_with() {
        let expired = r#"{"code": "unauthorized", "detail": "Expired."}"#;
        let answers = vec![
            replay::Answer::new(401, expired),
            renewed(),
            replay::Answer::new(200, op("running", "running")),
            replay::Answer::new(401, expired),
            renewed(),
            replay::Answer::new(200, op("done", "done")),
        ];
        let w = wait_renewing("stop-wait-401-twice", 3600, answers, operation::LIMIT);
        assert_eq!(w.r.unwrap().unwrap().status, "done");
        assert_eq!(lines(&w.got), [READ, RENEW, READ, READ, RENEW, READ]);
    }

    #[test]
    fn a_service_out_of_reach_says_so_at_once_when_the_login_needs_renewing() {
        // The first command after the token ran out: its renewal is the first call, and one that
        // never went out isn't tried till the deadline.
        let dir = login_running_out("stop-out-of-reach-renewing", 3600, -600);
        let client = Client::pausing("http://127.0.0.1:1", std::thread::sleep);
        let started = std::time::Instant::now();
        let e = stop(&client, &dir, operation::LIMIT, &mut |_| {}).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert_eq!(e.code, exit::FAILED, "{}", e.message);
        assert!(e.message.contains("127.0.0.1:1"), "{}", e.message);
    }

    #[test]
    fn the_wait_renews_before_reading_again_after_a_401_and_a_lost_renewal() {
        let expired = r#"{"code": "unauthorized", "detail": "Expired."}"#;
        let answers = vec![
            replay::Answer::new(401, expired),
            replay::Answer::new(replay::DROP, ""),
            replay::Answer::new(replay::DROP, ""),
            renewed(),
            replay::Answer::new(200, op("done", "done")),
        ];
        let w = wait_renewing("stop-wait-401-lost", 3600, answers, operation::LIMIT);
        assert_eq!(w.r.unwrap().unwrap().status, "done");
        assert_eq!(lines(&w.got), [READ, RENEW, RENEW, RENEW, READ]);
        assert_eq!(w.got[4].header("authorization"), Some("Bearer secret_b"));
    }

    #[test]
    fn after_a_401_and_a_lost_renewal_renews_before_sending_again() {
        let expired = r#"{"code": "unauthorized", "detail": "Expired."}"#;
        let answers = vec![
            replay::Answer::new(401, expired),
            replay::Answer::new(replay::DROP, ""),
            replay::Answer::new(replay::DROP, ""),
            renewed(),
            replay::Answer::new(200, boxes("stopped")),
        ];
        let (r, got, _) = stop_renewing("stop-401-lost", 3000, answers, operation::LIMIT);
        assert_eq!(r.unwrap(), 0);
        assert_eq!(lines(&got), [LIST, RENEW, RENEW, RENEW, LIST]);
        assert_eq!(got[4].header("authorization"), Some("Bearer secret_b"));
    }

    #[test]
    fn a_renewal_under_way_outlasts_the_deadline_and_is_saved() {
        // The first try never answers, cut at its own 10 s; the second goes within the grace,
        // though the wait's 2 s are long gone, and its pair is kept. Then the wait ends, exit 7.
        let started = std::time::Instant::now();
        let answers = vec![replay::Answer::new(replay::HANG, ""), renewed()];
        let w = wait_renewing("stop-renew-uncut", 30, answers, Duration::from_secs(2));
        assert!(w.r.unwrap().is_err());
        assert!(started.elapsed() >= Duration::from_secs(10), "{:?}", started.elapsed());
        assert_eq!(lines(&w.got), [RENEW, RENEW]);
        assert!(w.got.iter().all(|g| g.body.contains("refresh_token=secret_r")));
        let login = Login::read(&w.dir).unwrap().unwrap();
        assert_eq!(login.tokens().unwrap().0.expose(), "secret_b");
    }

    #[test]
    fn starts_no_renewal_once_the_time_is_up() {
        let dir = logged_in("stop-renew-none");
        let tokens = serde_json::json!({"access_token": "secret_a", "token_type": "Bearer",
            "expires_in": 30, "refresh_token": "secret_r"});
        Login::new(&dir, Kept::File)
            .at(crate::remote::client::TEST_SERVICE)
            .save(&serde_json::from_value(tokens).unwrap())
            .unwrap();
        let server = replay::serve_answers(vec![renewed()]);
        let client = Client::without_waits(&server.url);
        let session = session(&client, &dir).unwrap();
        let r =
            Request { by: Some(std::time::Instant::now()), ..Request::once("GET", "/v1/boxes") };
        let e = match session.call_keeping(&r, &mut None) {
            Err(Called::Late(e)) => e,
            other => panic!("{:?}", other.map(|a| a.status)),
        };
        assert_eq!(e.code, exit::TIMED_OUT);
        assert!(e.message.contains("no time was left to renew"), "{}", e.message);
        assert_eq!(server.requests().len(), 0);
    }

    #[test]
    fn a_renewal_in_the_wait_rides_out_the_network_and_a_busy_service() {
        // Lost, sent again and lost again: the wait tries again, with the same token.
        let answers = vec![
            replay::Answer::new(replay::DROP, ""),
            replay::Answer::new(replay::DROP, ""),
            renewed(),
            replay::Answer::new(200, op("done", "done")),
        ];
        let w = wait_renewing("stop-renew-lost", 30, answers, operation::LIMIT);
        assert_eq!(w.r.unwrap().unwrap().status, "done");
        assert_eq!(lines(&w.got), [RENEW, RENEW, RENEW, READ]);
        assert!(w.got[..3].iter().all(|g| g.body.contains("refresh_token=secret_r")));
        // Busy: the wait pauses as long as it asked before renewing again.
        let busy = r#"{"error": "temporarily_unavailable"}"#;
        let answers = vec![
            replay::Answer::new(503, busy).header("Retry-After", "7"),
            replay::Answer::new(503, busy).header("Retry-After", "7"),
            renewed(),
            replay::Answer::new(200, op("done", "done")),
        ];
        let w = wait_renewing("stop-renew-busy", 30, answers, operation::LIMIT);
        assert_eq!(w.r.unwrap().unwrap().status, "done");
        assert_eq!(lines(&w.got), [RENEW, RENEW, RENEW, READ]);
        assert!(w.pauses.contains(&Duration::from_secs(7)), "{:?}", w.pauses);
        // One that refuses the renewal ends the login.
        let refused = r#"{"error": "invalid_grant", "error_description": "Expired."}"#;
        let answers = vec![
            replay::Answer::new(503, busy).header("Retry-After", "1"),
            replay::Answer::new(503, busy).header("Retry-After", "1"),
            replay::Answer::new(400, refused),
        ];
        let w = wait_renewing("stop-renew-refused", 30, answers, operation::LIMIT);
        let e = w.r.unwrap_err();
        assert_eq!(e.code, exit::NOT_LOGGED_IN, "{}", e.message);
        assert_eq!(w.got.len(), 3);
    }

    #[test]
    fn says_what_there_is_to_say_without_waiting() {
        let dir = logged_in("stop-nothing");
        let none = r#"{"boxes": []}"#.to_string();
        for (list, calls) in [(boxes("stopped"), 1), (boxes("parked"), 1), (none, 1)] {
            let (r, got) = run(vec![replay::Answer::new(200, list)], &dir, operation::LIMIT);
            assert_eq!((r.unwrap(), got.len()), (0, calls));
        }
        // Stopped between the two calls.
        let stopped = serde_json::json!({"id": "box_a1", "state": "stopped"}).to_string();
        let answers =
            vec![replay::Answer::new(200, boxes("running")), replay::Answer::new(200, stopped)];
        assert_eq!(run(answers, &dir, operation::LIMIT).0.unwrap(), 0);
        // An answer that doesn't say how the box is.
        for odd in ["{}", r#"{"id": "box_a1", "state": "napping"}"#] {
            let answers =
                vec![replay::Answer::new(200, boxes("running")), replay::Answer::new(200, odd)];
            let e = run(answers, &dir, operation::LIMIT).0.unwrap_err();
            assert!(e.message.contains("didn't say how your box is"), "{}", e.message);
        }
        let deleting = r#"{"code": "box_deleting", "detail": "The box is on its way out."}"#;
        let answers =
            vec![replay::Answer::new(200, boxes("running")), replay::Answer::new(409, deleting)];
        let e = run(answers, &dir, operation::LIMIT).0.unwrap_err();
        assert_eq!(e.message, "The box is on its way out.");
        // Deleted between them.
        let gone = r#"{"code": "not_found", "detail": "No such box."}"#;
        let answers =
            vec![replay::Answer::new(200, boxes("running")), replay::Answer::new(404, gone)];
        let e = run(answers, &dir, operation::LIMIT).0.unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (exit::FAILED, "No such box."));
    }

    #[test]
    fn a_stop_that_waited_says_what_it_left() {
        let dir = logged_in("stop-left");
        let after = |list: replay::Answer| {
            let answers = vec![
                replay::Answer::new(200, boxes("creating")),
                replay::Answer::new(202, op("queued", "queued")),
                replay::Answer::new(200, op("done", "done")),
                list,
            ];
            let (r, got) = run(answers, &dir, operation::LIMIT);
            assert_eq!(got.len(), 4);
            r
        };
        assert_eq!(after(replay::Answer::new(200, boxes("stopped"))), Ok(0));
        assert_eq!(after(replay::Answer::new(200, boxes("parked"))), Ok(0));
        // The create failed, and took its box away.
        assert_eq!(after(replay::Answer::new(200, r#"{"boxes": []}"#)), Ok(0));
        let e = after(replay::Answer::new(200, boxes("running"))).unwrap_err();
        assert_eq!(e.code, exit::FAILED);
        assert!(e.message.contains("your box is running now"), "{}", e.message);
        let failed = r#"{"code": "internal_error", "detail": "Oops."}"#;
        let e = after(replay::Answer::new(500, failed)).unwrap_err();
        assert!(e.message.contains("the stop is done, but"), "{}", e.message);
    }

    #[test]
    fn gives_up_waiting_at_the_limit_and_says_a_cancelled_stop() {
        let dir = logged_in("stop-limit");
        let answers = vec![
            replay::Answer::new(200, boxes("starting")),
            replay::Answer::new(202, op("queued", "queued")),
            replay::Answer::new(replay::HANG, ""),
        ];
        let (r, got) = run(answers, &dir, Duration::from_secs(1));
        let e = r.unwrap_err();
        assert_eq!(e.code, exit::TIMED_OUT);
        assert!(e.message.contains("once what it's doing now ends"), "{}", e.message);
        assert!(e.message.contains("carries on without taskman"), "{}", e.message);
        assert_eq!(got.len(), 3);
        let answers = vec![
            replay::Answer::new(200, boxes("starting")),
            replay::Answer::new(202, op("queued", "queued")),
            replay::Answer::new(200, op("cancelled", "cancelled")),
        ];
        let e = run(answers, &dir, operation::LIMIT).0.unwrap_err();
        assert_eq!(e.code, exit::FAILED);
        assert!(e.message.starts_with("a later start cancelled the stop"), "{}", e.message);
        assert!(e.message.contains("`taskman remote stop` again"), "{}", e.message);
        // An id that can't go in a path is refused before any read.
        let odd = op("running", "running").replace("op_a1", "../boxes");
        let answers =
            vec![replay::Answer::new(200, boxes("running")), replay::Answer::new(202, odd)];
        let (r, got) = run(answers, &dir, operation::LIMIT);
        assert!(r.unwrap_err().message.contains("an action's id"));
        assert_eq!(got.len(), 2);
    }
}
